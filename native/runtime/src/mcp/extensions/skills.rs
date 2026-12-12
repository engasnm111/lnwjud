use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{Import, Listing, MAX_SKILLS, Read, Scope, Skill, digest, relative_path, slug};
use crate::{Result, RuntimeError};

const ROOTS: &[&str] = &[
    ".agents/skills/",
    ".github/skills/",
    ".claude/skills/",
    ".cursor/skills/",
    ".codex/skills/",
    ".lnwjud/skills/",
    "skills/",
];

// Parse only the two descriptive scalars. Body text, scripts, URLs and
// embedded YAML directives are never interpreted as runtime instructions.
fn frontmatter(text: &str) -> (&str, &str) {
    let raw = text.trim_start_matches('\u{feff}');
    let Some((header, rest)) = raw.split_once('\n') else {
        return ("", raw);
    };
    if header.trim_end() != "---" {
        return ("", raw);
    }
    let mut consumed = 0;
    for line in rest.split_inclusive('\n').take(128) {
        if line.trim_end() == "---" {
            return (&rest[..consumed], &rest[consumed + line.len()..]);
        }
        consumed += line.len();
    }
    ("", raw)
}

fn scalar<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.lines().find_map(|line| {
        let (key, raw) = line.split_once(':')?;
        let value = raw.trim().trim_matches(['\'', '"']);
        (key == name && !value.is_empty() && value != ">" && value != "|").then_some(value)
    })
}

pub(super) fn inspect(scope: &Scope<'_>, file: &str) -> Result<Skill> {
    let path = relative_path(file)?;
    let Some(folder) = path.strip_suffix("/SKILL.md") else {
        return Err(RuntimeError::Input(
            "Supply a workspace skill folder's SKILL.md".into(),
        ));
    };
    let content = scope.text(&path)?;
    let (header, body) = frontmatter(&content);
    if body.trim().is_empty() {
        return Err(RuntimeError::Input(
            "The skill document has no instructions".into(),
        ));
    }
    let name =
        scalar(header, "name").unwrap_or_else(|| folder.rsplit('/').next().unwrap_or_default());
    if !slug(name) {
        return Err(RuntimeError::Input(
            "Use a short skill name containing letters, digits, dots, dashes or underscores".into(),
        ));
    }
    let description = scalar(header, "description")
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|line| line.starts_with("# "))
        })
        .unwrap_or_default()
        .trim_start_matches('#')
        .trim()
        .chars()
        .take(512)
        .collect();
    Ok(Skill {
        name: name.to_owned(),
        description,
        path,
        sha256: digest(&content),
    })
}

struct Candidate {
    source: String,
    skill: Skill,
}

impl Candidate {
    fn id(&self) -> String {
        format!("{}:{}", self.source, self.skill.path)
    }
    fn metadata(&self) -> Value {
        json!({"id":self.id(),"skillId":self.id(),"source":self.source,"name":self.skill.name,
            "description":self.skill.description,"path":self.skill.path,"sha256":self.skill.sha256})
    }

    fn score(&self, query: &str, ranked: bool) -> usize {
        if query.is_empty() {
            return 1;
        }
        let name = self.skill.name.to_lowercase();
        let description = self.skill.description.to_lowercase();
        if name == query {
            return 1000;
        }
        if name.contains(query) {
            return 400;
        }
        if description.contains(query) {
            return 200;
        }
        if !ranked {
            return 0;
        }
        query
            .split_whitespace()
            .take(24)
            .map(|token| {
                if name.contains(token) {
                    5
                } else if description.contains(token) {
                    1
                } else {
                    0
                }
            })
            .sum()
    }
}

fn require_read(scope: &Scope<'_>, name: &str) -> Result<()> {
    let args = json!({"workspaceId":scope.id()});
    let (host, _) = scope.0.admit(name, args.as_object().unwrap())?;
    host.check_workspace(Some(scope.id()))
}

fn candidates(scope: &Scope<'_>) -> Result<(Vec<Candidate>, bool, usize)> {
    let registry = scope.registry()?;
    let mut skills = BTreeMap::new();
    for (path, skill) in registry.imports {
        skills.insert(
            path,
            Candidate {
                source: "imported".into(),
                skill,
            },
        );
    }
    for plugin in registry.plugins.into_values().filter(|p| p.enabled) {
        for skill in plugin.skills {
            skills
                .entry(skill.path.clone())
                .or_insert_with(|| Candidate {
                    source: format!("plugin:{}", plugin.name),
                    skill,
                });
        }
    }
    let files = scope.0.read_child(
        "search_files",
        json!({"workspaceId":scope.id(),"glob":"SKILL.md","maxResults":MAX_SKILLS}),
    )?;
    let mut skipped = 0;
    for path in files["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let path = path.replace('\\', "/");
        if skills.contains_key(&path) || !ROOTS.iter().any(|root| path.starts_with(root)) {
            continue;
        }
        match inspect(scope, &path) {
            Ok(skill) => {
                skills.insert(
                    path,
                    Candidate {
                        source: "workspace".into(),
                        skill,
                    },
                );
            }
            Err(
                RuntimeError::WorkspaceRead { .. }
                | RuntimeError::Input(_)
                | RuntimeError::Limit(_),
            ) => skipped += 1,
            Err(error) => return Err(error),
        }
    }
    Ok((
        skills.into_values().collect(),
        files["truncated"] == true,
        skipped,
    ))
}

pub(super) fn list(scope: &Scope<'_>, input: Listing, ranked: bool) -> Result<Value> {
    let limit = input.limit.unwrap_or(if ranked { 10 } else { MAX_SKILLS });
    let query = input
        .query
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if !(1..=MAX_SKILLS).contains(&limit)
        || query.chars().count() > 1024
        || (ranked && query.is_empty())
    {
        return Err(RuntimeError::Input(
            "Use a query up to 1024 characters and limit 1–64".into(),
        ));
    }
    if ranked {
        require_read(scope, "skills_list")?;
    }
    let (skills, cut, skipped) = candidates(scope)?;
    let mut scored: Vec<_> = skills
        .into_iter()
        .filter(|c| input.source.as_ref().is_none_or(|s| s == &c.source))
        .filter_map(|c| {
            let score = c.score(&query, ranked);
            (score > 0).then_some((score, c))
        })
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let truncated = cut || scored.len() > limit;
    let items: Vec<_> = scored
        .into_iter()
        .take(limit)
        .map(|(score, c)| {
            let mut item = c.metadata();
            if ranked {
                item["score"] = json!(score);
            }
            item
        })
        .collect();
    let field = if ranked { "matches" } else { "skills" };
    Ok(json!({(field):items,"returned":items.len(),"truncated":truncated,"skipped":skipped}))
}

pub(super) fn read(scope: &Scope<'_>, input: Read, load: bool) -> Result<Value> {
    require_read(scope, "skills_list")?;
    if load {
        require_read(scope, "skills_read")?;
    }
    let selector = input.skill_id.trim().trim_start_matches('$');
    if selector.is_empty()
        || selector.len() > 1280
        || input
            .goal_id
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 128)
    {
        return Err(RuntimeError::Input(
            "Use a skill ID returned by skills_list".into(),
        ));
    }
    let (skills, cut, _) = candidates(scope)?;
    let mut matching = skills.into_iter().filter(|c| {
        c.id() == selector
            || c.skill.name.eq_ignore_ascii_case(selector)
            || c.skill.path == selector
    });
    let candidate = matching
        .next()
        .ok_or_else(|| RuntimeError::NotFound("Skill not found in this workspace".into()))?;
    if matching.next().is_some() || (cut && candidate.skill.name.eq_ignore_ascii_case(selector)) {
        return Err(RuntimeError::Conflict(
            "Ambiguous or incomplete skill discovery. Use the full skill ID".into(),
        ));
    }
    let mut content = scope.text(&candidate.skill.path)?;
    if digest(&content) != candidate.skill.sha256 {
        return Err(RuntimeError::Conflict(
            "The skill changed after registration. Review and register the new document".into(),
        ));
    }
    let mut path = candidate.skill.path.clone();
    if let Some(relative) = input.relative_path.filter(|s| s != "SKILL.md") {
        let relative = relative_path(&relative)?;
        if !relative.ends_with(".md") {
            return Err(RuntimeError::Input(
                "Only Markdown references are supported".into(),
            ));
        }
        let (folder, _) = path.rsplit_once('/').ok_or(RuntimeError::Unavailable)?;
        path = format!("{folder}/{relative}");
        content = scope.text(&path)?;
    }
    let mut response = candidate.metadata();
    response["goalId"] = json!(input.goal_id);
    response["documentPath"] = json!(path);
    response["documentSha256"] = json!(digest(&content));
    response["content"] = if load {
        json!(frontmatter(&content).1.trim())
    } else {
        json!(content)
    };
    response["format"] = json!(if load { "instructions" } else { "markdown" });
    Ok(response)
}

pub(super) fn import(scope: &Scope<'_>, input: Import) -> Result<Value> {
    let mut skill = inspect(scope, &input.source_path)?;
    if let Some(name) = input.name {
        if !slug(&name) {
            return Err(RuntimeError::Input("Invalid skill name".into()));
        }
        skill.name = name;
    }
    if input.dry_run {
        return Ok(json!({"skill":skill,"dryRun":true,"imported":false,"changed":false}));
    }
    scope.update(|registry| {
        let previous = registry.imports.get(&skill.path);
        let changed = previous != Some(&skill);
        if changed && previous.is_some() && !input.overwrite_existing {
            return Err(RuntimeError::Conflict(
                "Use overwriteExisting after reviewing the changed skill".into(),
            ));
        }
        registry.imports.insert(skill.path.clone(), skill.clone());
        Ok(json!({"skill":skill,"dryRun":false,"imported":true,"changed":changed}))
    })
}

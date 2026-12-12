use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    desktop_ext::sensitive_diagnostic,
    store::{setting_from, write_setting},
};

const PACKAGE: &str = "ecc-universal";
const VERSION: &str = "2.2.1";
const MAX_ARTIFACTS: usize = 1024;
const MAX_DOCUMENT: usize = 64 * 1024;
const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Agent,
    Skill,
    Rule,
    Command,
    Instinct,
}

impl Kind {
    fn of(path: &str) -> Option<Self> {
        match path.split_once('/')? {
            ("agents", file) if file.ends_with(".md") => Some(Self::Agent),
            ("skills", file) if file.ends_with("/SKILL.md") => Some(Self::Skill),
            ("rules", file) if file.ends_with(".md") => Some(Self::Rule),
            ("commands", file) if file.ends_with(".md") => Some(Self::Command),
            ("skills", file)
                if file.contains("/instincts/")
                    && (file.ends_with(".yaml") || file.ends_with(".yml")) =>
            {
                Some(Self::Instinct)
            }
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Skill => "skill",
            Self::Rule => "rule",
            Self::Command => "command",
            Self::Instinct => "instinct",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Artifact {
    kind: Kind,
    relative_path: String,
    sha256: String,
    bytes: usize,
}

impl Artifact {
    fn id(&self) -> String {
        format!("ecc:{}:{}", self.kind.label(), self.relative_path)
    }

    fn metadata(&self) -> Value {
        json!({"id":self.id(),"kind":self.kind,"relativePath":self.relative_path,
            "sha256":self.sha256,"bytes":self.bytes,"activation":"text_only"})
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Metadata {
    lifecycle_scripts: usize,
    executable_entries: bool,
    hook_files: usize,
    workflow_files: usize,
    mcp_templates: usize,
    skipped_documents: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    root: String,
    manifest: String,
    metadata: Metadata,
    artifacts: Vec<Artifact>,
}

impl Pin {
    fn fingerprint(&self) -> Result<String> {
        Ok(digest(
            serde_json::to_vec(self).map_err(|_| RuntimeError::Unavailable)?,
        ))
    }
}

fn path_valid(path: &str) -> bool {
    path.len() <= 512
        && !sensitive_diagnostic(path)
        && !crate::files::secret_path(Path::new(path))
        && path.split('/').all(|p| {
            !matches!(p, "" | "." | "..")
                && !p.ends_with(['.', ' '])
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
        })
}

fn text(scope: &Scope<'_>, root: &str, path: &str) -> Result<String> {
    if !path_valid(root) || !path_valid(path) {
        return Err(invalid(
            "Use a non-sensitive, project-relative ECC package path",
        ));
    }
    let file = format!("{root}/{path}");
    let path = Path::new(&file);
    let data = scope.0.read_child(
        "read_file",
        json!({"workspaceId":scope.workspace(),"path":file}),
    )?;
    if scope.0.files.canonical_read_path(path)? != path {
        return Err(RuntimeError::Denied(
            "Linked ECC content is not allowed".into(),
        ));
    }
    let content = data["content"].as_str().ok_or(RuntimeError::Unavailable)?;
    if data["encoding"] != "utf8" || content.len() > MAX_DOCUMENT {
        return Err(RuntimeError::Limit(
            "ECC text must be UTF-8 and at most 64 KiB".into(),
        ));
    }
    Ok(content.to_owned())
}

fn inspect(scope: &Scope<'_>, root: &str) -> Result<Pin> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let raw = text(scope, root, "package.json")?;
    let manifest: Value =
        serde_json::from_str(&raw).map_err(|_| invalid("Invalid ECC package manifest"))?;
    if manifest["name"] != PACKAGE || manifest["version"] != VERSION {
        return Err(invalid("Select an ecc-universal 2.2.1 package"));
    }
    let mut metadata = Metadata {
        lifecycle_scripts: [
            "preinstall",
            "install",
            "postinstall",
            "prepare",
            "prepublish",
            "prepublishOnly",
            "prepack",
            "postpack",
        ]
        .iter()
        .filter(|&&key| !manifest["scripts"][key].is_null())
        .count(),
        executable_entries: !manifest["bin"].is_null(),
        ..Default::default()
    };
    let tree = scope.0.read_child(
        "workspace_tree",
        json!({
            "workspaceId":scope.workspace(),"path":root,"maxDepth":8,"maxEntries":5000
        }),
    )?;
    if tree["truncated"] != false {
        return Err(RuntimeError::Limit(
            "The ECC package exceeds the bounded directory scan".into(),
        ));
    }
    let mut artifacts = Vec::new();
    let mut bytes = 0;
    for item in tree["entries"]
        .as_array()
        .ok_or(RuntimeError::Unavailable)?
    {
        if item["type"] != "file" {
            continue;
        }
        let path = item["path"]
            .as_str()
            .ok_or(RuntimeError::Unavailable)?
            .replace('\\', "/");
        if path.starts_with("hooks/") {
            metadata.hook_files += 1;
        }
        if path.starts_with("workflows/") {
            metadata.workflow_files += 1;
        }
        if path.starts_with("mcp-configs/") {
            metadata.mcp_templates += 1;
        }
        let Some(kind) = Kind::of(&path) else {
            continue;
        };
        if !path_valid(&path) {
            metadata.skipped_documents += 1;
            continue;
        }
        if artifacts.len() >= MAX_ARTIFACTS || Instant::now() >= deadline {
            return Err(RuntimeError::Limit(
                "ECC document scan limit reached".into(),
            ));
        }
        let content = match text(scope, root, &path) {
            Ok(content) => content,
            Err(error)
                if error.code() == "SECRET_ACCESS_DENIED"
                    || matches!(error, RuntimeError::Limit(_)) =>
            {
                metadata.skipped_documents += 1;
                continue;
            }
            Err(error) => return Err(error),
        };
        bytes += content.len();
        if bytes > MAX_BYTES {
            return Err(RuntimeError::Limit(
                "ECC documents exceed the 16 MiB scan limit".into(),
            ));
        }
        artifacts.push(Artifact {
            kind,
            relative_path: path,
            sha256: digest(&content),
            bytes: content.len(),
        });
    }
    artifacts.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(Pin {
        root: root.to_owned(),
        manifest: digest(raw),
        metadata,
        artifacts,
    })
}

fn pin(scope: &Scope<'_>) -> Result<Option<Pin>> {
    let stored = setting_from(&*scope.0.store.connection()?, &scope.key("pin"))?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let pin: Option<Pin> = serde_json::from_str(&stored).map_err(|_| RuntimeError::Unavailable)?;
    if let Some(pin) = &pin
        && (!path_valid(&pin.root)
            || pin.artifacts.len() > MAX_ARTIFACTS
            || pin.artifacts.iter().any(|a| {
                !path_valid(&a.relative_path)
                    || Kind::of(&a.relative_path) != Some(a.kind)
                    || a.bytes > MAX_DOCUMENT
            }))
    {
        return Err(RuntimeError::Unavailable);
    }
    Ok(pin)
}

fn required(scope: &Scope<'_>) -> Result<Pin> {
    pin(scope)?.ok_or_else(|| {
        RuntimeError::Denied("Preview and configure a local ECC package first".into())
    })
}

fn selected(scope: &Scope<'_>) -> Result<Pin> {
    let pin = required(scope)?;
    if digest(text(scope, &pin.root, "package.json")?) != pin.manifest {
        return Err(RuntimeError::Conflict(
            "ECC manifest changed. Review the package again".into(),
        ));
    }
    Ok(pin)
}

pub(super) fn verify(scope: &Scope<'_>) -> Result<()> {
    selected(scope).map(drop)
}

pub(super) fn status(scope: &Scope<'_>, input: Status) -> Result<Value> {
    let stored = pin(scope)?;
    let Some(root) = input
        .source_path
        .as_deref()
        .or_else(|| stored.as_ref().map(|p| p.root.as_str()))
    else {
        return Ok(
            json!({"status":"needs_setup","available":false,"ready":false,
            "packageName":PACKAGE,"expectedVersion":VERSION,"configured":false}),
        );
    };
    let pin = inspect(scope, &root.replace('\\', "/"))?;
    let fingerprint = pin.fingerprint()?;
    let matches = stored
        .as_ref()
        .map(Pin::fingerprint)
        .transpose()?
        .as_deref()
        == Some(&fingerprint);
    let available = !pin.artifacts.is_empty();
    let mut counts = BTreeMap::new();
    for item in &pin.artifacts {
        *counts.entry(item.kind.label()).or_insert(0usize) += 1;
    }
    Ok(
        json!({"packageName":PACKAGE,"version":VERSION,"sourcePath":pin.root,
        "configured":stored.is_some(),"matchesPin":matches,"available":available,
        "ready":matches && available,"packageFingerprint":fingerprint,"manifestSha256":pin.manifest,
        "pinScope":"local_manifest_and_text_catalog","counts":counts,"metadata":pin.metadata,
        "documents":pin.artifacts.len(),"maxDepth":8,"maxDocumentBytes":MAX_DOCUMENT}),
    )
}

pub(super) fn configure(scope: &Scope<'_>, input: Configure) -> Result<Value> {
    let key = scope.key("pin");
    if !input.enabled {
        write_setting(&*scope.0.store.connection()?, &key, "null")?;
        return Ok(json!({"enabled":false,"ready":false,"memoryRetained":true}));
    }
    let root = input
        .source_path
        .ok_or_else(|| invalid("Supply the ECC sourcePath"))?;
    let expected = input
        .package_fingerprint
        .ok_or_else(|| invalid("Supply packageFingerprint from ecc_status"))?;
    let pin = inspect(scope, &root.replace('\\', "/"))?;
    if pin.artifacts.is_empty() {
        return Err(invalid("The package contains no readable ECC documents"));
    }
    if pin.fingerprint()? != expected {
        return Err(RuntimeError::Conflict(
            "ECC package fingerprint mismatch".into(),
        ));
    }
    let stored = serde_json::to_string(&pin).map_err(|_| RuntimeError::Unavailable)?;
    write_setting(&*scope.0.store.connection()?, &key, &stored)?;
    Ok(
        json!({"enabled":true,"ready":true,"packageFingerprint":expected,"documents":pin.artifacts.len()}),
    )
}

pub(super) fn catalog(scope: &Scope<'_>, input: Catalog) -> Result<Value> {
    let pin = selected(scope)?;
    let limit = input.limit.unwrap_or(40);
    let offset = input.offset.unwrap_or(0);
    let query = input.query.unwrap_or_default().trim().to_ascii_lowercase();
    if query.len() > 160 || !(1..=100).contains(&limit) || offset > MAX_ARTIFACTS {
        return Err(invalid("Check ECC catalog query length and paging bounds"));
    }
    let matches: Vec<_> = pin
        .artifacts
        .iter()
        .filter(|a| {
            input.kind.is_none_or(|k| k == a.kind) && a.id().to_ascii_lowercase().contains(&query)
        })
        .collect();
    let artifacts: Vec<_> = matches
        .iter()
        .skip(offset)
        .take(limit)
        .map(|a| a.metadata())
        .collect();
    Ok(
        json!({"total":matches.len(),"returned":artifacts.len(),"offset":offset,
        "truncated":offset+artifacts.len()<matches.len(),"artifacts":artifacts,"snapshot":true,
        "packageFingerprint":pin.fingerprint()?}),
    )
}

pub(super) fn load(scope: &Scope<'_>, input: Load) -> Result<Value> {
    let pin = selected(scope)?;
    let item = pin
        .artifacts
        .iter()
        .find(|a| a.id() == input.id)
        .ok_or_else(|| RuntimeError::NotFound("Unknown ECC catalog document".into()))?;
    let content = text(scope, &pin.root, &item.relative_path)?;
    if digest(&content) != item.sha256 {
        return Err(RuntimeError::Conflict(
            "ECC document changed. Review the package again".into(),
        ));
    }
    Ok(json!({"artifact":item.metadata(),"content":content,"contentType":"untrusted_text"}))
}

pub(super) fn scan(scope: &Scope<'_>) -> Result<Value> {
    let stored = required(scope)?;
    let current = inspect(scope, &stored.root)?;
    let drift = current.fingerprint()? != stored.fingerprint()?;
    let m = &current.metadata;
    let mut findings = Vec::new();
    for (present, label) in [
        (drift, "pin_changed"),
        (m.lifecycle_scripts > 0, "package_lifecycle_scripts"),
        (m.executable_entries, "executable_entries"),
        (m.hook_files > 0, "hook_files"),
        (m.workflow_files > 0, "workflow_files"),
        (m.mcp_templates > 0, "external_server_templates"),
        (m.skipped_documents > 0, "skipped_documents"),
    ] {
        if present {
            findings.push(label);
        }
    }
    Ok(
        json!({"mode":"static_metadata","scope":"manifest_and_visible_text_catalog",
        "maxDepth":8,"pinChanged":drift,"findings":findings,"metadata":m,
        "documents":current.artifacts.len(),"externalScannerRun":false}),
    )
}

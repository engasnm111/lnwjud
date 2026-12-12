use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Install, Plugin, Remove, Scope, Toggle, digest, relative_path, skills, slug};
use crate::{Result, RuntimeError, store::full_bypass_enabled};

// No hooks, commands, environment data, network references or external
// providers can be registered through this format.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    skills: Vec<String>,
}

fn inspect(scope: &Scope<'_>, file: &str) -> Result<Plugin> {
    let source = relative_path(file)?;
    if !source.ends_with(".json") {
        return Err(RuntimeError::Input(
            "Use a workspace-local plugin JSON manifest".into(),
        ));
    }
    let text = scope.text(&source)?;
    let manifest: Manifest = serde_json::from_str(&text).map_err(|_| {
        RuntimeError::Input(
            "Only name, version, description and a skills array of SKILL.md paths are allowed"
                .into(),
        )
    })?;
    if !slug(&manifest.name)
        || !slug(&manifest.version)
        || manifest.description.chars().count() > 512
        || !(1..=8).contains(&manifest.skills.len())
    {
        return Err(RuntimeError::Input(
            "Supply a plugin name and version, short description and one to eight skill paths"
                .into(),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut skills = Vec::new();
    for file in manifest.skills {
        let skill = skills::inspect(scope, &file)?;
        if !seen.insert(skill.path.clone()) {
            return Err(RuntimeError::Input("Duplicate plugin skill path".into()));
        }
        skills.push(skill);
    }
    Ok(Plugin {
        name: manifest.name,
        version: manifest.version,
        description: manifest.description,
        source,
        sha256: digest(&text),
        enabled: false,
        skills,
    })
}

pub(super) fn install(scope: &Scope<'_>, input: Install) -> Result<Value> {
    let mut plugin = inspect(scope, &input.source)?;
    if input.name.is_some_and(|v| v != plugin.name)
        || input.version.is_some_and(|v| v != plugin.version)
    {
        return Err(RuntimeError::Conflict(
            "Plugin name or version differs from the manifest".into(),
        ));
    }
    plugin.enabled = input.enabled;
    scope.update(|registry| {
        if registry.plugins.contains_key(&plugin.name) {
            return Err(RuntimeError::Conflict(
                "Plugin already installed. Remove it before replacement".into(),
            ));
        }
        let result = json!({
            "installed": true, "changed": true, "name": plugin.name,
            "enabled": plugin.enabled, "version": plugin.version, "sha256": plugin.sha256
        });
        registry.plugins.insert(plugin.name.clone(), plugin);
        Ok(result)
    })
}

pub(super) fn toggle(scope: &Scope<'_>, input: Toggle, enabled: bool) -> Result<Value> {
    let missing = || RuntimeError::NotFound("Plugin is not installed for this workspace".into());
    let expected = scope
        .registry()?
        .plugins
        .remove(&input.name)
        .ok_or_else(missing)?;
    if enabled {
        let mut current = inspect(scope, &expected.source)?;
        current.enabled = expected.enabled;
        if expected != current {
            return Err(RuntimeError::Conflict(
                "Plugin manifest or skill content changed since installation".into(),
            ));
        }
    }
    scope.update(|registry| {
        let plugin = registry.plugins.get_mut(&input.name).ok_or_else(missing)?;
        if *plugin != expected {
            return Err(RuntimeError::Conflict(
                "The plugin registration changed. Retry after reviewing it".into(),
            ));
        }
        let changed = plugin.enabled != enabled;
        plugin.enabled = enabled;
        Ok(json!({"name":input.name,"changed":changed,"enabled":enabled}))
    })
}

pub(super) fn remove(scope: &Scope<'_>, input: Remove) -> Result<Value> {
    if !input.user_confirmed && !full_bypass_enabled(&*scope.0.store.connection()?, scope.0.actor)?
    {
        return Err(RuntimeError::Denied(
            "Confirm removal of this plugin registration".into(),
        ));
    }
    scope.update(|registry| {
        let removed = registry.plugins.remove(&input.name).is_some();
        Ok(json!({
            "name": input.name, "removed": removed, "changed": removed, "sourceFilesRemoved": false
        }))
    })
}

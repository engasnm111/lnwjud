//! Legacy schedule inventory is read-only. Host continuation uses its own protocol.
use super::{McpHost, ToolContract, decode_tool, policy::Permission, workspace_files::read_tool};
use crate::{Result, RuntimeError};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Action {
    List,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    workspace_id: Option<String>,
    action: Action,
    dry_run: Option<bool>,
}

pub(super) fn tools() -> [ToolContract; 1] {
    [read_tool::<Request>(
        "scheduler",
        "List local legacy task names matching the lnwjud naming convention. Does not return commands, confirm ownership, run tasks or change schedules. Host scheduled continuations are separate. dryRun skips enumeration.",
    )]
}
pub(super) fn permission(name: &str) -> Option<Permission> {
    (name == "scheduler").then_some(Permission::Read)
}
fn valid(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
#[cfg(any(windows, test))]
fn windows_names(data: &[u8]) -> BTreeSet<String> {
    String::from_utf8_lossy(data)
        .lines()
        .filter_map(|line| {
            let (name, _) = line.strip_prefix("\"\\")?.split_once("\",\"")?;
            let prefix = name.get(..6)?;
            (prefix.eq_ignore_ascii_case("lnwjud") && valid(name)).then(|| name.to_owned())
        })
        .collect()
}
#[cfg(windows)]
fn names() -> Result<BTreeSet<String>> {
    Ok(windows_names(&crate::shell::scheduled_task_listing()?))
}

#[cfg(any(unix, test))]
fn unix_name(name: &str) -> Option<&str> {
    let leaf = name
        .strip_prefix("com.lnwjud.")
        .and_then(|s| s.strip_suffix(".plist"))
        .or_else(|| name.strip_prefix("lnwjud-")?.strip_suffix(".timer"))?;
    valid(leaf).then_some(leaf)
}
#[cfg(unix)]
fn names() -> Result<BTreeSet<String>> {
    let home = directories::BaseDirs::new().ok_or(RuntimeError::Unavailable)?;
    let (dir, suffix) = if cfg!(target_os = "macos") {
        ("Library/LaunchAgents", ".plist")
    } else {
        (".config/systemd/user", ".timer")
    };
    let path = home.home_dir().join(dir);
    let mut names = BTreeSet::new();
    if !path.try_exists()? {
        return Ok(names);
    }
    if path.symlink_metadata()?.file_type().is_symlink() {
        return Err(RuntimeError::Unavailable);
    }
    for file in std::fs::read_dir(path)? {
        let file = file?;
        if let Some(name) = file.file_name().to_str()
            && name.ends_with(suffix)
            && let Some(task) = unix_name(name)
            && file.file_type()?.is_file()
        {
            names.insert(task.to_owned());
            if names.len() > 512 {
                return Err(RuntimeError::Limit("Too many legacy schedules".into()));
            }
        }
    }
    Ok(names)
}

pub(super) fn invoke(host: &McpHost, name: &str, args: Map<String, Value>) -> Result<Value> {
    let req: Request = decode_tool(name, args)?;
    host.check_workspace(req.workspace_id.as_deref())?;
    let Action::List = req.action;
    let backend = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "launchd"
    } else {
        "systemd-user"
    };
    if req.dry_run == Some(true) {
        return Ok(json!({"readOnly":true,"dryRun":true,"backend":backend,"enumerated":false}));
    }
    let tasks = names()?;
    if tasks.len() > 512 {
        return Err(RuntimeError::Limit("Too many legacy schedules".into()));
    }
    if tasks
        .iter()
        .any(|task| crate::files::contains_credentials(task.as_bytes()))
    {
        return Err(crate::files::secret_access_denied());
    }
    Ok(
        json!({"readOnly":true,"backend":backend,"enumerated":true,"tasks":tasks.into_iter().map(|name|json!({"name":name})).collect::<Vec<_>>() }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory_drops_unrelated_names_and_never_returns_scheduler_commands() {
        let output = br#""\Other","time","private"
"\LnwjudTest","time","discard"
"\LnwjudTest","time","duplicate"
"\Folder\LnwjudPrivate","time","hidden"
"\Lnwjud\Other","time","hidden""#;
        assert_eq!(
            windows_names(output),
            BTreeSet::from(["LnwjudTest".to_owned()])
        );
        assert_eq!(unix_name("com.lnwjud.example.plist"), Some("example"));
        assert_eq!(unix_name("lnwjud-build.timer"), Some("build"));
        assert_eq!(unix_name("other.timer"), None);
        assert_eq!(unix_name("lnwjud-x.service"), None);
        assert!(serde_json::from_value::<Request>(json!({"action":"run"})).is_err());
        assert!(serde_json::from_value::<Request>(json!({"action":"list","command":"x"})).is_err());
    }
}

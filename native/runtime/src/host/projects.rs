use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use super::{ACTIVE_WORKSPACES, ProfileHost, SELECTED_WORKSPACE, backup};
use crate::{
    Result, RuntimeError,
    files::WorkspaceFiles,
    goals, jobs,
    store::{
        Workspace, WorkspaceRegistration, is_project_path, register_workspace_from, setting_from,
        workspace_registration, workspace_registrations, write_setting,
    },
};
use rusqlite::{Connection, ErrorCode, TransactionBehavior};
use serde::Serialize;

pub(super) struct ProjectSnapshot {
    pub workspaces: Vec<Workspace>,
    pub archived_workspaces: Vec<WorkspaceRegistration>,
    pub selected_workspace_id: Option<String>,
    pub active_workspaces: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeletedWorkspace {
    deleted: bool,
    workspace_id: String,
    root_path: PathBuf,
    backup_id: String,
}

impl ProfileHost {
    pub(super) fn project_snapshot(&self) -> Result<ProjectSnapshot> {
        let database = self.state.connection()?;
        let registrations = workspace_registrations(&database)?;
        let selection = ProjectSelection::read(&database, &registrations, &self.data)?;
        let (archived_workspaces, workspaces): (Vec<_>, Vec<_>) = registrations
            .into_iter()
            .filter(|entry| !is_generated_machine_root(&entry.workspace))
            .partition(|entry| entry.archived_at.is_some());
        Ok(ProjectSnapshot {
            workspaces: workspaces
                .into_iter()
                .map(|entry| entry.workspace)
                .collect(),
            archived_workspaces,
            selected_workspace_id: selection.primary,
            active_workspaces: selection.active,
        })
    }

    pub(super) fn add_project(&self, path: &Path) -> Result<Workspace> {
        if !path.is_absolute() {
            return Err(RuntimeError::Input(
                "Choose an absolute path to a project folder".to_owned(),
            ));
        }
        let canonical = dunce::canonicalize(path)?;
        self.check_project_path(&canonical)?;
        let mut database = self.state.connection()?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let registration = register_workspace_from(&transaction, path, &canonical)?;
        let workspace = registration.workspace;
        self.check_project_directory(&workspace)?;
        if registration.archived_at.is_some() {
            transaction.execute(
                "UPDATE workspaces SET archived_at = NULL WHERE id = ?1",
                [&workspace.id],
            )?;
        }
        let mut selection = self.current_selection(&transaction)?;
        selection.select(&workspace.id);
        selection.persist(&transaction)?;
        transaction.commit()?;
        Ok(workspace)
    }

    pub(super) fn select_workspace(&self, id: &str) -> Result<Workspace> {
        let mut database = self.state.connection()?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace = manageable_workspace(&transaction, id)?;
        check_unarchived(&workspace)?;
        self.check_project_directory(&workspace.workspace)?;
        let mut selection = self.current_selection(&transaction)?;
        selection.select(id);
        selection.persist(&transaction)?;
        transaction.commit()?;
        Ok(workspace.workspace)
    }

    pub(super) fn set_project_access(&self, id: &str, enabled: bool) -> Result<()> {
        if !enabled && self.is_running_mcp_project(id) {
            return Err(RuntimeError::Conflict(
                "Stop MCP before disabling the project it serves".to_owned(),
            ));
        }
        let mut database = self.state.connection()?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace = manageable_workspace(&transaction, id)?;
        let mut selection = self.current_selection(&transaction)?;
        if enabled {
            check_unarchived(&workspace)?;
            self.check_project_directory(&workspace.workspace)?;
            selection.activate(id);
        } else {
            selection.deactivate(id);
        }
        selection.persist(&transaction)?;
        transaction.commit()?;
        Ok(())
    }

    pub(super) fn set_workspace_archived(
        &self,
        id: &str,
        archived: bool,
    ) -> Result<WorkspaceRegistration> {
        self.state.mcp_processes.refresh_all();
        self.state.desktop_processes.refresh_all();
        let _mutation = self.state.enter_unleased_mutation(id)?;
        let mut database = self.state.connection()?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let registration = manageable_workspace(&transaction, id)?;
        if archived == registration.archived_at.is_some() {
            return Ok(registration);
        }
        if archived {
            self.require_idle_project(&transaction, id)?;
            transaction.execute(
                "UPDATE workspaces SET archived_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE id = ?1",
                [id],
            )?;
            self.current_selection(&transaction)?
                .persist(&transaction)?;
        } else {
            self.check_project_directory(&registration.workspace)?;
            self.current_selection(&transaction)?
                .persist(&transaction)?;
            transaction.execute(
                "UPDATE workspaces SET archived_at = NULL WHERE id = ?1",
                [id],
            )?;
        }
        let result = workspace_registration(&transaction, id)?;
        transaction.commit()?;
        Ok(result)
    }

    pub(super) fn delete_workspace(
        &self,
        id: &str,
        user_confirmed: bool,
    ) -> Result<DeletedWorkspace> {
        if !user_confirmed {
            return Err(RuntimeError::Denied(
                "Removing a workspace registration requires confirmation".to_owned(),
            ));
        }
        self.state.mcp_processes.refresh_all();
        self.state.desktop_processes.refresh_all();
        let _mutation = self.state.enter_unleased_mutation(id)?;
        let mut database = self.state.connection()?;
        manageable_workspace(&database, id)?;
        self.require_idle_project(&database, id)?;
        let backup_id = backup::create_from(&database, &self.data)?.id;

        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let registration = manageable_workspace(&transaction, id)?;
        self.require_idle_project(&transaction, id)?;
        if let Err(error) = transaction.execute("DELETE FROM workspaces WHERE id = ?1", [id]) {
            if matches!(error, rusqlite::Error::SqliteFailure(ref failure, _) if failure.code == ErrorCode::ConstraintViolation)
            {
                return Err(RuntimeError::Conflict(
                    "This workspace has retained runtime records that require its registration"
                        .to_owned(),
                ));
            }
            return Err(error.into());
        }
        self.current_selection(&transaction)?
            .persist(&transaction)?;
        transaction.commit()?;
        Ok(DeletedWorkspace {
            deleted: true,
            workspace_id: registration.workspace.id,
            root_path: registration.workspace.real_root_path,
            backup_id,
        })
    }

    fn current_selection(&self, database: &Connection) -> Result<ProjectSelection> {
        ProjectSelection::read(database, &workspace_registrations(database)?, &self.data)
    }

    fn check_project_path(&self, path: &Path) -> Result<()> {
        if !is_project_path(path, &self.data) {
            return Err(RuntimeError::Denied(
                "Choose a project folder outside the application profile".to_owned(),
            ));
        }
        Ok(())
    }

    fn check_project_directory(&self, workspace: &Workspace) -> Result<()> {
        self.check_project_path(&workspace.real_root_path)?;
        let canonical = dunce::canonicalize(&workspace.root_path)?;
        self.check_project_path(&canonical)?;
        if !crate::store::same_workspace_path(&canonical, &workspace.real_root_path) {
            return Err(RuntimeError::Conflict(
                "The registered workspace now resolves to a different directory".to_owned(),
            ));
        }
        WorkspaceFiles::open(workspace.clone())?;
        Ok(())
    }

    fn is_running_mcp_project(&self, id: &str) -> bool {
        self.mcp
            .as_ref()
            .is_some_and(|mcp| !mcp.task.is_finished() && mcp.workspace_id == id)
    }

    fn require_idle_project(&self, database: &Connection, id: &str) -> Result<()> {
        if self.is_running_mcp_project(id) || self.fixed_stdio_workspace.as_deref() == Some(id) {
            return Err(RuntimeError::Conflict(
                "Stop MCP before changing the registration for the project it serves".to_owned(),
            ));
        }
        if self
            .state
            .activity
            .view()?
            .0
            .iter()
            .any(|event| event.workspace == id)
            || jobs::active_in_workspace(database, id)?
            || self.state.desktop_processes.blocks_workspace_mutation(id)
            || self.state.mcp_processes.has_active_in_workspace(id)?
            || self.state.legacy_writer_is_active(id)?
        {
            return Err(RuntimeError::Conflict(
                "Wait for this project's running work before changing its registration".to_owned(),
            ));
        }
        goals::verify_file_mutation_lease(database, id, "desktop-project-management", None)
    }
}

struct ProjectSelection {
    primary: Option<String>,
    active: Vec<String>,
}

impl ProjectSelection {
    fn read(
        database: &Connection,
        registrations: &[WorkspaceRegistration],
        profile: &Path,
    ) -> Result<Self> {
        let available: HashSet<_> = registrations
            .iter()
            .filter(|entry| {
                entry.archived_at.is_none()
                    && !is_machine_root(&entry.workspace.root_path)
                    && is_project_path(&entry.workspace.real_root_path, profile)
            })
            .map(|entry| entry.workspace.id.as_str())
            .collect();
        let mut seen = HashSet::new();
        let active: Vec<String> = setting_from(database, ACTIVE_WORKSPACES)?
            .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|id| available.contains(id.as_str()) && seen.insert(id.clone()))
            .collect();
        let mut selection = Self {
            primary: active.first().cloned(),
            active,
        };
        if let Some(primary) = setting_from(database, SELECTED_WORKSPACE)?
            && selection.active.contains(&primary)
        {
            selection.select(&primary);
        }
        Ok(selection)
    }

    fn activate(&mut self, id: &str) {
        if !self.active.iter().any(|entry| entry == id) {
            self.active.push(id.to_owned());
        }
        if self.primary.is_none() {
            self.primary = Some(id.to_owned());
        }
    }

    fn select(&mut self, id: &str) {
        self.active.retain(|entry| entry != id);
        self.active.insert(0, id.to_owned());
        self.primary = Some(id.to_owned());
    }

    fn deactivate(&mut self, id: &str) {
        self.active.retain(|entry| entry != id);
        if self.primary.as_deref() == Some(id) {
            self.primary = self.active.first().cloned();
        }
    }

    fn persist(&self, database: &Connection) -> Result<()> {
        let active = serde_json::to_string(&self.active).map_err(|_| RuntimeError::Unavailable)?;
        write_setting(database, ACTIVE_WORKSPACES, &active)?;
        if let Some(primary) = &self.primary {
            write_setting(database, SELECTED_WORKSPACE, primary)?;
        } else {
            database.execute("DELETE FROM settings WHERE key = ?1", [SELECTED_WORKSPACE])?;
        }
        Ok(())
    }
}

fn manageable_workspace(database: &Connection, id: &str) -> Result<WorkspaceRegistration> {
    let registration = workspace_registration(database, id)?;
    let workspace = &registration.workspace;
    if is_machine_root(&workspace.root_path) || is_machine_root(&workspace.real_root_path) {
        return Err(RuntimeError::Denied(
            "Machine-root registrations are managed automatically".to_owned(),
        ));
    }
    Ok(registration)
}

fn check_unarchived(registration: &WorkspaceRegistration) -> Result<()> {
    if registration.archived_at.is_some() {
        return Err(RuntimeError::Conflict(
            "Restore the archived workspace before activating it".to_owned(),
        ));
    }
    Ok(())
}

fn is_drive_root(path: &Path) -> bool {
    path.to_str().is_some_and(|text| {
        matches!(text.as_bytes(), [drive, b':', b'\\' | b'/'] if drive.is_ascii_alphabetic())
    })
}

fn is_machine_root(path: &Path) -> bool {
    (path.is_absolute() && path.parent().is_none()) || is_drive_root(path)
}

fn is_generated_machine_root(workspace: &Workspace) -> bool {
    is_drive_root(&workspace.root_path)
        && workspace
            .display_name
            .trim()
            .to_ascii_lowercase()
            .strip_prefix("local disk ")
            .is_some_and(
                |drive| matches!(drive.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic()),
            )
}

#[cfg(test)]
mod tests {
    use rusqlite::{OpenFlags, params};
    use serde_json::{Value, json};
    use std::fs;

    use super::*;
    use crate::{desktop_profile, host::DesktopRequest, profile_ipc, store::DATABASE_NAME};

    async fn request(host: &mut ProfileHost, mut body: Value) -> Value {
        body["requestId"] = 1.into();
        let request = DesktopRequest::decode(body.to_string().as_bytes()).unwrap();
        host.desktop_request(request).await.0
    }

    #[tokio::test]
    async fn desktop_projects_and_settings_preserve_the_legacy_profile() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let old_data = fixture.path().join("legacy");
        fs::create_dir(&old_data)?;
        let old_database = old_data.join(DATABASE_NAME);
        let source = Connection::open(&old_database)?;
        source.execute_batch(include_str!(
            "../../../../packages/storage/src/migrations/001_initial.sql"
        ))?;
        source.execute_batch(
            "CREATE TABLE schema_migrations (id TEXT PRIMARY KEY NOT NULL);
             INSERT INTO schema_migrations VALUES ('001_initial');
             ALTER TABLE workspaces ADD COLUMN archived_at TEXT;",
        )?;
        for (position, id) in ["alpha", "beta", "historical"].into_iter().enumerate() {
            let workspace = fixture.path().join(id);
            fs::create_dir(&workspace)?;
            fs::write(workspace.join("keep.txt"), id)?;
            let workspace = dunce::canonicalize(workspace)?;
            let created = format!("2026-10-0{}T00:00:00.000Z", position + 1);
            let archived = (id == "historical").then_some("2026-10-10T00:00:00.000Z");
            source.execute(
                "INSERT INTO workspaces VALUES (?1, ?1, ?2, ?2, ?3, ?4)",
                params![id, workspace.to_str(), created, archived],
            )?;
        }
        let manual = fixture.path().join("manual tools").join("tunnel-client");
        let harness = json!({
            "schemaVersion": 1,
            "enabled": true,
            "profile": "custom",
            "applyTo": "all_workspaces",
            "autoProjectAssessment": false,
            "hostedCi": "local_only",
            "allowNoGit": true,
            "custom": {
                "analysis": "cross_file",
                "review": "risk_based",
                "validation": "strict",
                "docsImpactCheck": true,
            },
        });
        for (key, value) in [
            (
                ACTIVE_WORKSPACES,
                r#"["alpha", "beta", "historical"]"#.to_owned(),
            ),
            (SELECTED_WORKSPACE, "beta".to_owned()),
            ("ui_locale", "en".to_owned()),
            ("permission_profile", "safe".to_owned()),
            ("mcp_poll_wait_seconds", "17".to_owned()),
            ("engineering_harness_settings_v1", harness.to_string()),
            (
                "engineering_harness_workspace_overrides_v1",
                r#"{"beta":{"mode":"on","profile":"senior"}}"#.to_owned(),
            ),
            ("tunnel_client_path", manual.to_string_lossy().into_owned()),
            ("tunnel_auto_reconnect", " NO ".to_owned()),
            ("update_check_on_startup", " OFF ".to_owned()),
        ] {
            write_setting(&source, key, &value)?;
        }
        drop(source);
        let old_bytes = fs::read(&old_database)?;
        let native = desktop_profile::initialize_isolated(
            &fixture.path().join("native"),
            Some(&old_data),
            None,
        )?;
        let mut host = ProfileHost::open(&native.data_path)?;
        host.desktop_initialized = true;
        host.desktop_startup = false;
        let snapshot = request(&mut host, json!({"command": "snapshot"})).await;
        let snapshot = &snapshot["value"];
        assert_eq!(snapshot["locale"], "en");
        assert_eq!(snapshot["permissionProfile"], "safe");
        assert_eq!(snapshot["selectedWorkspaceId"], "beta");
        assert_eq!(snapshot["activeWorkspaces"], json!(["beta", "alpha"]));
        assert_eq!(profile_ipc::active_workspace(&host.state, None)?.id, "beta");
        assert_eq!(snapshot["archivedWorkspaces"][0]["id"], "historical");
        assert_eq!(
            snapshot["archivedWorkspaces"][0]["archivedAt"],
            "2026-10-10T00:00:00.000Z"
        );
        assert_eq!(snapshot["userSettings"]["mcpPollWaitSeconds"], 17);
        assert_eq!(snapshot["userSettings"]["updateCheckOnStartup"], false);
        assert_eq!(snapshot["userSettings"]["tunnelAutoReconnect"], false);
        assert_eq!(snapshot["userSettings"]["engineeringHarness"], harness);
        assert_eq!(
            snapshot["userSettings"]["engineeringHarnessDiagnostic"],
            Value::Null
        );
        assert_eq!(
            snapshot["userSettings"]["engineeringHarnessWorkspaceOverrides"]["beta"]["mode"],
            "on"
        );
        assert_eq!(
            snapshot["dependencySettings"]["tunnel_client"]["path"],
            json!(manual)
        );
        assert_eq!(
            snapshot["dependencySettings"]["tunnel_client"]["present"],
            false
        );

        let mut draft = snapshot["userSettings"].clone();
        draft["engineeringHarness"]["profile"] = "strict".into();
        let updated = request(
            &mut host,
            json!({"command": "setUserSettings", "settings": draft}),
        )
        .await;
        assert_eq!(
            updated["value"]["settings"]["engineeringHarness"]["profile"],
            "strict"
        );
        assert_eq!(
            updated["value"]["settings"]["engineeringHarness"]["hostedCi"],
            "local_only"
        );

        let restore = request(
            &mut host,
            json!({
                "command": "setWorkspaceArchived", "workspaceId": "historical", "archived": false,
            }),
        )
        .await;
        assert_eq!(restore["value"]["archivedAt"], Value::Null);
        assert_eq!(host.snapshot()?.active_workspaces, ["beta", "alpha"]);
        let select = request(
            &mut host,
            json!({
                "command": "selectWorkspace", "workspaceId": "historical",
            }),
        )
        .await;
        assert_eq!(select["value"]["id"], "historical");
        assert_eq!(
            host.state.setting(SELECTED_WORKSPACE)?.as_deref(),
            Some("historical")
        );

        host.fixed_stdio_workspace = Some("historical".to_owned());
        assert!(matches!(
            host.set_workspace_archived("historical", true),
            Err(RuntimeError::Conflict(_))
        ));
        host.fixed_stdio_workspace = None;
        let archive = request(
            &mut host,
            json!({
                "command": "setWorkspaceArchived", "workspaceId": "historical", "archived": true,
            }),
        )
        .await;
        assert!(archive["value"]["archivedAt"].is_string());
        assert_eq!(
            host.snapshot()?.selected_workspace_id.as_deref(),
            Some("beta")
        );
        let added = request(
            &mut host,
            json!({"command": "addProject", "path": fixture.path().join("historical")}),
        )
        .await;
        assert_eq!(added["value"]["id"], "historical");
        assert_eq!(
            host.snapshot()?.selected_workspace_id.as_deref(),
            Some("historical")
        );
        host.set_workspace_archived("historical", true)?;
        assert_eq!(
            request(&mut host, json!({
                "command": "deleteWorkspace", "workspaceId": "historical", "userConfirmed": false,
            })).await["error"]["code"],
            "PERMISSION_DENIED"
        );
        assert!(!native.data_path.join("backups").exists());
        let removed = request(
            &mut host,
            json!({
                "command": "deleteWorkspace", "workspaceId": "historical", "userConfirmed": true,
            }),
        )
        .await;
        assert_eq!(removed["value"]["deleted"], true);
        let backup_id = removed["value"]["backupId"].as_str().unwrap();
        let created = request(&mut host, json!({"command": "createBackup"})).await;
        assert_eq!(created["value"]["reason"], "manual");
        let listed = request(&mut host, json!({"command": "listBackups"})).await;
        let listed = listed["value"]
            .as_array()
            .expect("listBackups returns an array");
        assert!(listed.iter().any(|backup| backup["id"] == backup_id));
        assert!(listed.iter().any(|backup| backup == &created["value"]));
        let backup_path = native
            .data_path
            .join("backups")
            .join(format!("{backup_id}.sqlite"));
        let before = Connection::open_with_flags(backup_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let saved: String = before.query_row(
            "SELECT display_name FROM workspaces WHERE id = 'historical'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(saved, "historical");
        assert_eq!(
            fs::read_to_string(fixture.path().join("historical/keep.txt"))?,
            "historical"
        );
        assert!(host.snapshot()?.archived_workspaces.is_empty());
        assert_eq!(fs::read(&old_database)?, old_bytes);
        Ok(())
    }

    #[tokio::test]
    async fn settings_save_preserves_unsupported_rows_and_rejects_partial_updates() -> Result<()> {
        let data = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        host.desktop_initialized = true;
        host.desktop_startup = false;
        let unknown_harness = r#"{"schemaVersion":2,"enabled":true}"#;
        {
            let database = host.state.connection()?;
            write_setting(
                &database,
                "engineering_harness_settings_v1",
                unknown_harness,
            )?;
            write_setting(&database, "retired_setting", "keep this value")?;
        }

        let snapshot = host.snapshot()?;
        assert!(!snapshot.engineering_enabled);
        assert_eq!(
            snapshot.user_settings["engineeringHarnessDiagnostic"],
            "unsupported_schema_version"
        );
        assert_eq!(snapshot.user_settings["mcpIdleTimeoutMs"], 300_000);
        let accepted = request(
            &mut host,
            json!({
                "command": "setUserSettings",
                "settings": {"updateAutoCheck": false, "updateAutoDownload": false},
            }),
        )
        .await;
        assert_eq!(accepted["value"]["settings"]["updateAutoCheck"], false);
        assert_eq!(accepted["value"]["settings"]["updateAutoDownload"], false);
        assert_eq!(
            host.state.setting("update_auto_download")?.as_deref(),
            Some("false")
        );
        assert_eq!(
            host.state.setting("update_auto_check")?.as_deref(),
            Some("false")
        );

        let saved = request(
            &mut host,
            json!({
                "command": "setUserSettings",
                "settings": {
                    "updateAutoCheck": false, "updateIntervalMinutes": 12,
                    "tunnelAutoReconnect": true, "codexToolsEnabled": true, "closeBehavior": "quit",
                    "engineeringHarnessWorkspaceOverrides": {"one": {"mode": "off"}},
                },
            }),
        )
        .await;
        assert_eq!(saved["value"]["restartRequired"], false);
        assert_eq!(saved["value"]["settings"]["updateAutoCheck"], false);
        assert_eq!(saved["value"]["settings"]["updateIntervalMinutes"], 12);
        assert_eq!(saved["value"]["settings"]["tunnelAutoReconnect"], true);
        assert_eq!(saved["value"]["settings"]["codexToolsEnabled"], true);
        assert_eq!(
            host.state
                .setting("engineering_harness_settings_v1")?
                .as_deref(),
            Some(unknown_harness)
        );
        assert_eq!(
            host.state.setting("retired_setting")?.as_deref(),
            Some("keep this value")
        );
        drop(host);
        let reopened = ProfileHost::open(data.path())?;
        let settings = reopened.snapshot()?.user_settings;
        assert_eq!(settings["updateIntervalMinutes"], 12);
        assert_eq!(settings["closeBehavior"], "quit");
        assert_eq!(
            settings["engineeringHarnessWorkspaceOverrides"]["one"]["mode"],
            "off"
        );
        Ok(())
    }
}

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use super::{ACTIVE_WORKSPACES, ProfileHost, SELECTED_WORKSPACE, backup};
use crate::{
    Result, RuntimeError,
    files::WorkspaceFiles,
    jobs,
    store::{
        Workspace, WorkspaceRegistration, is_project_path, setting_from, workspace_registration,
        workspace_registrations, write_setting,
    },
};
use rusqlite::{Connection, TransactionBehavior, params};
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

    pub(super) fn add_project(
        &self,
        path: &Path,
        confirmation: Option<&str>,
    ) -> Result<serde_json::Value> {
        if !path.is_absolute() {
            return Err(RuntimeError::Input(
                "Choose an absolute path to a project folder".to_owned(),
            ));
        }
        let canonical = dunce::canonicalize(path)?;
        self.check_project_path(&canonical)?;
        let mut database = self.state.connection()?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if confirmation.is_none()
            && let Some(removed) = crate::store::removed_registration(
                &transaction,
                path.to_str()
                    .ok_or_else(|| RuntimeError::Input("Invalid project path".into()))?,
                canonical
                    .to_str()
                    .ok_or_else(|| RuntimeError::Input("Invalid project path".into()))?,
                crate::store::directory_identity(&canonical).as_deref(),
            )?
        {
            return Ok(serde_json::json!(removed));
        }
        let registration =
            crate::store::register_project(&transaction, path, &canonical, confirmation)?;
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
        Ok(serde_json::json!(workspace))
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
        let _mutation = self.state.enter_mutation(id)?;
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
        let _mutation = self.state.enter_mutation(id)?;
        let mut database = self.state.connection()?;
        manageable_workspace(&database, id)?;
        self.require_idle_project(&database, id)?;
        let backup_id = backup::create_from(&database, &self.data)?.id;

        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let registration = manageable_workspace(&transaction, id)?;
        self.require_idle_project(&transaction, id)?;
        // Older profiles have no identity yet. A missing root must never prevent
        // removal, but cannot subsequently qualify for a history link.
        let identity = crate::store::directory_identity(&registration.workspace.real_root_path);
        transaction.execute(
            "INSERT INTO native_registrations(workspace_id, directory_identity, original_root, removed_at)
             SELECT id, ?2, root_path, strftime('%Y-%m-%dT%H:%M:%fZ','now') FROM workspaces WHERE id = ?1
             ON CONFLICT(workspace_id) DO UPDATE SET
                original_root = excluded.original_root, removed_at = excluded.removed_at",
            params![id, identity],
        )?;
        // Free the legacy UNIQUE root_path slot. The original spelling and the
        // canonical path stay in the database, outside the registration view.
        transaction.execute(
            "UPDATE workspaces SET root_path = 'removed:' || id WHERE id = ?1",
            [id],
        )?;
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
        if database.query_row(
            "SELECT EXISTS(SELECT 1 FROM goals WHERE workspace_id = ?1 AND status IN ('active','blocked'))",
            [id], |row| row.get::<_, bool>(0),
        )? {
            return Err(RuntimeError::Conflict(
                "This project has an open Goal. Review its status in Doctor before removing it.".into(),
            ));
        }
        if database.query_row(
            "SELECT EXISTS(SELECT 1 FROM native_approvals WHERE workspace_id = ?1
             AND decision IN ('pending','approved') AND expires > unixepoch())",
            [id],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(RuntimeError::Conflict(
                "A project approval is pending or unused. Resolve it or wait for expiry.".into(),
            ));
        }
        if self
            .state
            .shell_jobs
            .list()
            .iter()
            .any(|job| job["workspaceId"] == id)
        {
            return Err(RuntimeError::Conflict(
                "A shell task is running in this project. Check Live Logs and retry after it ends."
                    .into(),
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
        {
            return Err(RuntimeError::Conflict(
                "Wait for this project's running work before changing its registration".to_owned(),
            ));
        }
        Ok(())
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

    fn seed_history(db: &Connection, id: &str) -> Result<()> {
        for status in ["completed", "cancelled"] {
            let goal = format!("{id}-{status}");
            db.execute(
                "INSERT INTO goals (id, workspace_id, goal_key, owner_client_id, objective, plan_json,
                    status, revision, current_phase, next_action, created_at, updated_at)
                 VALUES (?1, ?2, ?1, 'fixture', 'example', '{\"steps\":[]}', ?3, 2, 'done', '',
                    CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
                params![goal, id, status],
            )?;
            for revision in 1..=2 {
                db.execute(
                    "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary,
                        step_updates_json, next_action, blockers_json, evidence_json, active_task_ids_json, created_at)
                     VALUES (?1, ?2, ?3, 'done', 'evidence', '[]', '', '[]', '[]', '[]', CURRENT_TIMESTAMP)",
                    params![format!("{goal}-{revision}"), goal, revision],
                )?;
            }
        }
        Ok(())
    }

    fn assert_history(db: &Connection, id: &str) -> Result<()> {
        let counts: (i64, i64, i64, i64) = db.query_row(
            "SELECT count(DISTINCT g.id), count(c.id),
                (SELECT count(*) FROM native_engineering_jobs WHERE workspace_id = ?1),
                (SELECT count(*) FROM pragma_foreign_key_check)
             FROM goals g LEFT JOIN goal_checkpoints c ON g.id = c.goal_id
             WHERE g.workspace_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        assert_eq!(counts, (2, 4, 0, 0));
        Ok(())
    }

    #[tokio::test]
    async fn unregister_preserves_completed_goals_checkpoints_and_git_across_restart() -> Result<()>
    {
        let fixture = tempfile::tempdir()?;
        let data = fixture.path().join("profile");
        let root = fixture.path().join("โครงการ A");
        let other = fixture.path().join("B");
        fs::create_dir(&other)?;
        let repository = git2::Repository::init(&root).unwrap();
        fs::write(root.join("keep.txt"), b"keep")?;
        let before = fs::read(root.join(".git/HEAD"))?;
        let status = || repository.status_file(Path::new("keep.txt")).unwrap();
        let original = status();
        let mut host = ProfileHost::open(&data)?;
        host.desktop_initialized = true;
        host.desktop_startup = false;
        let id = host.add_project(&root, None)?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let b = host.add_project(&other, None)?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        host.set_project_access(&id, false)?;
        seed_history(&*host.state.connection()?, &id)?;
        assert!(host.delete_workspace(&id, false).is_err());
        assert_eq!(host.project_snapshot()?.workspaces.len(), 2);
        let response = request(
            &mut host,
            json!({
                "command":"deleteWorkspace", "workspaceId":id, "userConfirmed":true
            }),
        )
        .await;
        assert_eq!(response["value"]["deleted"], true, "{response}");
        let backup = response["value"]["backupId"].as_str().unwrap();
        let saved = Connection::open_with_flags(
            data.join(format!("backups/{backup}.sqlite")),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        assert_history(&saved, &id)?;
        assert!(workspace_registration(&saved, &id).is_ok());
        drop(host);
        let host = ProfileHost::open(&data)?;
        let view = host.project_snapshot()?;
        assert_eq!(view.selected_workspace_id.as_ref(), Some(&b));
        assert_eq!(view.active_workspaces, [b]);
        assert_eq!(view.workspaces.len(), 1);
        assert!(view.archived_workspaces.is_empty());
        assert!(host.select_workspace(&id).is_err());
        assert!(host.set_project_access(&id, true).is_err());
        assert!(host.set_workspace_archived(&id, false).is_err());
        assert_history(&*host.state.connection()?, &id)?;
        assert_eq!(fs::read(root.join("keep.txt"))?, b"keep");
        assert_eq!(fs::read(root.join(".git/HEAD"))?, before);
        assert_eq!(status(), original);
        Ok(())
    }

    #[tokio::test]
    async fn unregister_is_atomic_and_refuses_live_work_but_not_a_missing_root() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let data = fixture.path().join("profile");
        let root = fixture.path().join("project A");
        fs::create_dir(&root)?;
        let host = ProfileHost::open(&data)?;
        let id = host.add_project(&root, None)?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let shell = host.state.shell_jobs.start(&id, "fixture", "test");
        assert!(host.delete_workspace(&id, true).is_err());
        assert!(!shell.cancelled());
        drop(shell);
        let activity =
            host.state
                .activity
                .begin(&id, "project_check", &uuid::Uuid::new_v4().to_string(), "s");
        assert!(host.delete_workspace(&id, true).is_err());
        activity.finish("SUCCESS");
        let permit = host.state.enter_mutation(&id)?;
        assert!(host.delete_workspace(&id, true).is_err());
        drop(permit);
        host.state.connection()?.execute(
            "INSERT INTO native_approvals VALUES ('approval',?1,'fixture','write','a','b','pending',unixepoch()+60)", [&id],
        )?;
        assert!(host.delete_workspace(&id, true).is_err());
        host.state
            .connection()?
            .execute("UPDATE native_approvals SET decision='denied'", [])?;
        seed_history(&*host.state.connection()?, &id)?;
        for status in ["active", "blocked"] {
            host.state
                .connection()?
                .execute("UPDATE goals SET status=?1", [status])?;
            assert!(host.delete_workspace(&id, true).is_err());
        }
        host.state
            .connection()?
            .execute("UPDATE goals SET status='completed'", [])?;
        assert!(!data.join("backups").exists());
        fs::write(data.join("backups"), "obstruction")?;
        assert!(host.delete_workspace(&id, true).is_err());
        assert_eq!(host.project_snapshot()?.active_workspaces, [id.clone()]);
        fs::remove_file(data.join("backups"))?;
        host.state.connection()?.execute_batch(
            "CREATE TEMP TRIGGER simulate_failure BEFORE UPDATE OF root_path ON workspaces
             BEGIN SELECT RAISE(ABORT,'injected interruption'); END;",
        )?;
        assert!(host.delete_workspace(&id, true).is_err());
        assert_eq!(
            host.project_snapshot()?.selected_workspace_id.as_ref(),
            Some(&id)
        );
        host.state
            .connection()?
            .execute_batch("DROP TRIGGER simulate_failure")?;
        fs::rename(&root, fixture.path().join("moved"))?;
        host.delete_workspace(&id, true)?;
        drop(host);
        let host = ProfileHost::open(&data)?;
        assert!(host.project_snapshot()?.selected_workspace_id.is_none());
        assert!(profile_ipc::active_workspaces(&host.state)?.is_empty());
        assert!(host.state.list_workspaces()?.is_empty());
        assert_history(&*host.state.connection()?, &id)?;
        Ok(())
    }

    #[tokio::test]
    async fn unregister_never_restores_old_access_or_confuses_a_replacement_folder() -> Result<()> {
        use crate::desktop_ext::{DoctorGoalsArgs, doctor_goals};
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("project");
        fs::create_dir(&root)?;
        let host = ProfileHost::open(&fixture.path().join("data"))?;
        let original = host.add_project(&root, None)?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let goals = |id: &str| {
            doctor_goals(
                &host.state,
                DoctorGoalsArgs {
                    workspace_id: id.into(),
                    view: Some("results".into()),
                },
            )
        };
        let stale = crate::mcp::McpHost::new(
            host.registered_files(&original)?,
            host.state.clone(),
            crate::profile_ipc::STDIO_ACTOR,
        );
        seed_history(&*host.state.connection()?, &original)?;
        host.delete_workspace(&original, true)?;
        assert!(host.state.register_workspace(&root).is_err());
        assert!(host.registered_files(&original).is_err());
        assert!(goals(&original).is_err());
        let offer = host.add_project(&root, None)?;
        assert!(host.state.list_workspaces()?.is_empty());
        assert!(host.add_project(&root, Some("wrong")).is_err());
        let linked = host.add_project(&root, offer["confirmation"].as_str())?;
        let current = linked["id"].as_str().unwrap();
        assert_ne!(current, original);
        assert!(
            stale
                .invoke("workspace_info".into(), Default::default())
                .await
                .is_error
                .unwrap_or(false)
        );
        drop(stale); // Release the fixture's open directory handle before replacing it.
        assert!(host.set_project_access(&original, true).is_err());
        let known = crate::store::directory_identity(&root).is_some();
        assert_eq!(offer["linkHistory"], known);
        assert_eq!(
            goals(current)?.as_array().unwrap().len(),
            if known { 2 } else { 0 }
        );
        host.delete_workspace(current, true)?;
        let stale_offer = host.add_project(&root, None)?;
        fs::rename(&root, fixture.path().join("before"))?;
        fs::create_dir(&root)?;
        if known {
            assert!(
                host.add_project(&root, stale_offer["confirmation"].as_str())
                    .is_err()
            );
        }
        let replacement = host.add_project(&root, None)?;
        assert_eq!(replacement["linkHistory"], false);
        let new = host.add_project(&root, replacement["confirmation"].as_str())?;
        assert_ne!(new["id"], current);
        assert_eq!(goals(new["id"].as_str().unwrap())?, json!([]));
        assert_history(&*host.state.connection()?, &original)?;
        Ok(())
    }

    #[tokio::test]
    async fn unregister_migrates_v3_keeps_hundreds_of_goals_and_restores_the_snapshot() -> Result<()>
    {
        use crate::host::backup_restore;
        let fixture = tempfile::tempdir()?;
        let profile = fixture.path().join("profile");
        let a = fixture.path().join("A");
        let b = fixture.path().join("B");
        fs::create_dir(&a)?;
        fs::create_dir(&b)?;
        let host = ProfileHost::open(&profile)?;
        let other = host.add_project(&b, None)?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let id = host.add_project(&a, None)?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        // Reconstruct a 6.0.8 database with its original six-column workspace table.
        {
            let db = host.state.connection()?;
            seed_history(&db, &id)?;
            db.execute_batch(
                "DROP VIEW workspace_history; DROP VIEW registered_workspaces;
                DROP TABLE native_registrations; PRAGMA user_version=3;",
            )?;
            db.execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<300)
                 INSERT INTO goals(id,workspace_id,goal_key,owner_client_id,objective,plan_json,
                    status,revision,current_phase,next_action,created_at,updated_at)
                 SELECT 'closed-'||x,?1,'key-'||x,'test','history','{}','completed',0,'done','',
                        '2099-01-01','2099-01-01' FROM n",
                [&id],
            )?;
            db.execute(
                "INSERT INTO native_engineering_jobs VALUES
                ('job','closed-1',?1,'client','gate','local','{}','{}','digest',NULL,'digest',0,
                 'completed',0,NULL,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
                [&id],
            )?;
        }
        drop(host);
        let host = ProfileHost::open(&profile)?;
        let results = crate::desktop_ext::doctor_goals(
            &host.state,
            crate::desktop_ext::DoctorGoalsArgs {
                workspace_id: id.clone(),
                view: Some("results".into()),
            },
        )?;
        assert_eq!(results.as_array().unwrap().len(), 2);
        assert_eq!(
            host.project_snapshot()?.selected_workspace_id.as_ref(),
            Some(&id)
        );
        host.state
            .connection()?
            .execute("UPDATE native_engineering_jobs SET state='unknown'", [])?;
        assert!(host.delete_workspace(&id, true).is_err());
        host.state
            .connection()?
            .execute("UPDATE native_engineering_jobs SET state='completed'", [])?;
        let removed = host.delete_workspace(&id, true)?;
        assert_eq!(host.project_snapshot()?.active_workspaces, [other]);
        let check_counts = |host: &ProfileHost| -> Result<()> {
            let counts: (i64,i64,i64,i64) = host.state.connection()?.query_row(
                "SELECT count(*), (SELECT count(*) FROM goal_checkpoints),
                    (SELECT count(*) FROM native_engineering_jobs), (SELECT count(*) FROM pragma_foreign_key_check)
                 FROM goals", [], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
            assert_eq!(counts, (302, 4, 1, 0));
            Ok(())
        };
        check_counts(&host)?;
        let choice = backup_restore::inspect(&host.state, removed.backup_id)?;
        backup_restore::schedule(&host.state, choice.backup_id, &choice.sha256, true)?;
        drop(host);
        let restored = ProfileHost::open(&profile)?;
        assert_eq!(restored.project_snapshot()?.selected_workspace_id, Some(id));
        check_counts(&restored)?;
        Ok(())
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

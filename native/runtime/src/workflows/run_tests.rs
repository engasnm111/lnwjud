use super::*;
use crate::{
    desktop_ext::{self, CancelTaskArgs, ResourceSnapshotArgs, TaskResultArgs},
    host::ProfileHost,
    store::write_setting,
};
use std::fs;

struct Fixture {
    host: ProfileHost,
    workspace: String,
    root: tempfile::TempDir,
    _data: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Result<Self> {
        let data = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(root.path())?.id;
        {
            let db = host.state.connection()?;
            write_setting(&db, ACTIVE_WORKSPACES, &json!([workspace]).to_string())?;
            write_setting(&db, SELECTED_WORKSPACE, &workspace)?;
            write_setting(&db, "permission_profile", "safe")?;
        }
        fs::write(
            root.path().join("sample.CSV"),
            "\u{feff}id,region,description\r\n001,ก,\"a\nb\"\r\n001,ก,c\r\n1,ก,e\r\n001,ข,f\r\n,ข,g\r\n",
        )?;
        Ok(Self {
            host,
            workspace,
            root,
            _data: data,
        })
    }
    fn draft(&self) -> Result<Value> {
        prepare_desktop(
            &self.host.state,
            decode(
                json!({"workspaceId":self.workspace,"templateId":"data-audit",
         "inputs":{"inputPath":"sample.CSV","keyColumns":"id,region"}}),
            )?,
        )
    }
    fn launch(&self, draft: Value, confirmed: bool) -> Result<Value> {
        start(
            &self.host.state,
            self.host.owner.clone(),
            &self.workspace,
            draft,
            "request-1",
            confirmed,
            Connections {
                review_with_codex: false,
                local: None,
                tunnel: None,
                remote: Arc::default(),
            },
        )
    }
    fn seed(&self, state: &str) -> Result<String> {
        let store = &self.host.state;
        let goal=store.run_goal(&self.workspace,OWNER,decode(json!({
            "goalKey":state,"objective":"Exercise recovery and cancellation","scheduledContinuation":"off",
            "plan":{"steps":[{"id":"execute","title":"Execute"},{"id":"report","title":"Report"}]}
        }))?)?;
        let id = goal["goalId"].as_str().unwrap().to_string();
        let db = store.connection()?;
        db.execute("INSERT INTO native_workflow_runs(goal_id, workspace_id,intent,binding,template,state,started_at)
        VALUES(?1,?2,?1,'fixture','template-report',?3,?4)",params![id,self.workspace,state,now()])?;
        checkpoint(
            &db,
            &self.workspace,
            &id,
            state,
            "test worker",
            json!([]),
            false,
        )?;
        Ok(id)
    }
}

#[tokio::test]
async fn draft_validation_replay_and_composite_csv() -> Result<()> {
    let f = Fixture::new()?;
    let store = &f.host.state;
    let draft = f.draft()?;
    assert!(f.launch(draft.clone(), false).is_err());
    let mut edited = draft.clone();
    edited["steps"][0]["title"] = json!("different");
    assert!(f.launch(edited.clone(), true).is_err());
    write_setting(&*store.connection()?, "permission_profile", "balanced")?;
    assert!(f.launch(draft.clone(), true).is_err());
    write_setting(&*store.connection()?, "permission_profile", "safe")?;
    let path = f.root.path().join("sample.CSV");
    let before = fs::read(&path)?;
    fs::write(&path, "id,region\n1,X\n")?;
    assert!(f.launch(draft.clone(), true).is_err());
    fs::write(&path, &before)?;
    assert!(get(store, &f.workspace, None)?.is_null());
    let first = f.launch(draft.clone(), true)?;
    let id = first["runId"].as_str().unwrap();
    assert_eq!(f.launch(draft.clone(), true)?["runId"], id);
    assert!(matches!(
        f.launch(edited, true),
        Err(RuntimeError::Conflict(_))
    ));
    let last = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let status = get(store, &f.workspace, Some(id)).unwrap();
            if !status["finishedAt"].is_null() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(last["state"], "completed", "{last}");
    assert_eq!(last["result"]["duplicateGroups"], 1);
    assert_eq!(last["result"]["duplicateRows"], 2);
    assert_eq!(last["result"]["duplicatePositions"], json!([[2, 3]]));
    assert_eq!(last["result"]["blankPositions"], json!([6]));
    assert_eq!(last["result"]["blankKeys"], 1);
    assert_eq!(last["goalRevision"], 5);
    assert!(!last["canCancel"].as_bool().unwrap());
    assert_eq!(cancel(store, &f.workspace, id, true)?, last);
    assert_eq!(fs::read(path)?, before);
    assert_eq!(
        store
            .connection()?
            .query_row("SELECT COUNT(*) FROM goals", [], |r| r.get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn doctor_cancels_only_its_worker_and_recovery_never_replays() -> Result<()> {
    let f = Fixture::new()?;
    let store = &f.host.state;
    let id = f.seed("running")?;
    let other = f.seed("queued")?;
    let status = || get(store, &f.workspace, Some(&id));
    let resources = desktop_ext::resource_snapshot(
        store,
        ResourceSnapshotArgs {
            workspace_id: f.workspace.clone(),
            goal_id: Some(id.clone()),
        },
    )?;
    assert_eq!(resources["resources"][0]["ownership"], "owned");
    assert_eq!(resources["resources"][0]["canCancel"], true);
    let args = |task: &str, yes| CancelTaskArgs {
        workspace_id: f.workspace.clone(),
        goal_id: id.clone(),
        provider: "process".into(),
        task_id: task.into(),
        user_confirmed: yes,
    };
    assert!(desktop_ext::cancel_goal_task(store, args(&id, false)).is_err());
    assert_eq!(
        desktop_ext::cancel_goal_task(store, args(&other, true))?["status"],
        "not_found"
    );
    assert_eq!(status()?["state"], "running");
    assert_eq!(
        desktop_ext::cancel_goal_task(store, args(&id, true))?["status"],
        "cancellation_requested"
    );
    assert_eq!(status()?["state"], "cancelling");
    assert_eq!(get(store, &f.workspace, Some(&other))?["state"], "queued");
    let job = Job {
        store: store.clone(),
        workspace: f.workspace.clone(),
        id: id.clone(),
        draft: f.draft()?,
        start: Instant::now(),
    };
    assert!(
        job.publish(|| panic!("cancelled job must not publish"))
            .is_err()
    );
    settle(store, &f.workspace, &id, Err(conflict("cancel")), false)?;
    assert_eq!(status()?["state"], "cancelled");
    assert_eq!(
        desktop_ext::task_result(
            store,
            TaskResultArgs {
                workspace_id: f.workspace.clone(),
                goal_id: id.clone()
            }
        )?["status"],
        "cancelled"
    );
    recover(store)?;
    let recovered = get(store, &f.workspace, Some(&other))?;
    assert_eq!(recovered["state"], "interrupted");
    recover(store)?;
    assert_eq!(get(store, &f.workspace, Some(&other))?, recovered);
    assert_eq!(fs::read_dir(f.root.path())?.count(), 1);
    Ok(())
}

#[tokio::test]
async fn doctor_rechecks_report_content_even_after_a_completed_goal() -> Result<()> {
    let f = Fixture::new()?;
    let store = &f.host.state;
    let id = f.seed("publishing")?;
    let path = dunce::canonicalize(f.root.path())?.join("evidence.xlsx");
    fs::write(&path, b"fixture")?;
    let hash = hex::encode(Sha256::digest(b"fixture"));
    store.connection()?.execute("UPDATE native_workflow_runs SET state='completed',finished_at=?1,result_json=?2 WHERE goal_id=?3",
       params![now(),json!({"artifacts":[{"path":path,"sha256":hash,"kind":"xlsx","sizeBytes":7,"verification":"verified"}]}).to_string(),id])?;
    store
        .connection()?
        .execute("UPDATE goals SET status='completed' WHERE id=?1", [&id])?;
    let read = || {
        desktop_ext::task_result(
            store,
            TaskResultArgs {
                workspace_id: f.workspace.clone(),
                goal_id: id.clone(),
            },
        )
    };
    let verified = read()?;
    assert_eq!(verified["artifacts"][0]["verification"], "verified");
    assert_eq!(verified["observedChanges"][0]["action"], "created");
    fs::write(&path, b"changed")?;
    assert_eq!(read()?["artifacts"][0]["verification"], "failed");
    fs::remove_file(&path)?;
    assert_eq!(read()?["artifacts"][0]["verification"], "failed");
    Ok(())
}

#[tokio::test]
async fn project_evidence_is_bound_to_command_and_worktree_without_exporting_arguments()
-> Result<()> {
    let f = Fixture::new()?;
    let store = &f.host.state;
    let goal = f.seed("running")?;
    let facts = json!({"commit":"current","sourceDigest":"clean"});
    for (id, command, sha, digest, state, exit) in [
        ("a", "test", "old", "clean", "completed", 0),
        ("b", "test", "current", "dirty", "completed", 0),
        ("c", "build", "current", "clean", "completed", 0),
        ("d", "test", "current", "clean", "failed", 1),
        ("e", "echo", "current", "clean", "completed", 0),
    ] {
        let operation = json!({"executable":"C:\\tools\\cargo.exe","args":[command,"sensitive-argument"],"environment":{"TOKEN":"private"}});
        store.connection()?.execute("INSERT INTO native_engineering_jobs
            VALUES(?1,?2,?3,'owner','focused_validation','windows','{}',?4,'policy',?5,?6,0,?7,?8,NULL,?9,?9)",
            params![id,goal,f.workspace,operation.to_string(),sha,digest,state,exit,now()])?;
    }
    let read = |focus| super::super::analysis::evidence(store, &f.workspace, &facts, focus);
    let (tests, stale, truncated) = read("tests")?;
    assert!(stale && !truncated);
    assert_eq!(tests.len(), 1);
    assert_eq!(tests[0]["state"], "failed");
    assert_eq!(tests[0]["jobId"], "d");
    let (builds, stale, _) = read("build")?;
    assert!(!stale);
    assert_eq!(builds.len(), 1);
    assert_eq!(builds[0]["jobId"], "c");
    let all = json!(read("general")?.0).to_string();
    assert!(!all.contains("sensitive-argument") && !all.contains("private"));
    Ok(())
}

#[tokio::test]
async fn optional_review_never_sends_on_disable_or_denial_and_preserves_local_findings()
-> Result<()> {
    let f = Fixture::new()?;
    let store = &f.host.state;
    let id = f.seed("running")?;
    let job = Job {
        store: store.clone(),
        workspace: f.workspace.clone(),
        id: id.clone(),
        draft: f.draft()?,
        start: Instant::now(),
    };
    let mut local = json!({"findings":[{"reason":"fixture"}]});
    review::run(&job, &mut local).await;
    assert_eq!(local["aiReview"]["status"], "unavailable");
    assert_eq!(local["findings"][0]["reason"], "fixture");
    assert!(crate::file_edit::pending(store)?.is_empty());
    let mut c = job.draft;
    c["local"]["policyDigest"] = json!("different");
    assert!(check_policy(&*store.connection()?, &f.workspace, &c).is_err());
    store.connection()?.execute(
        "UPDATE native_workflow_runs SET result_json=?1 WHERE goal_id=?2",
        params![local.to_string(), id],
    )?;
    store.connection()?.execute(
        "UPDATE native_workflow_runs SET state='cancelling' WHERE goal_id=?1",
        [&id],
    )?;
    settle(
        store,
        &f.workspace,
        &id,
        Err(RuntimeError::Unavailable),
        false,
    )?;
    let saved = get(store, &f.workspace, Some(&id))?;
    assert_eq!(saved["state"], "cancelled");
    assert_eq!(saved["result"]["findings"][0]["reason"], "fixture");
    assert_eq!(saved["result"]["aiReview"]["status"], "cancelled");
    Ok(())
}

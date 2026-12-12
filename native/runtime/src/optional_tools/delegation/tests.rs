use super::*;
use ledger::Phase;

fn sample(id: &str, instruction: &str) -> Work {
    Work {
        id: id.to_owned(),
        instruction: instruction.to_owned(),
        depends_on: Vec::new(),
    }
}

#[test]
fn plans_disallow_duplicate_prompts_and_forward_dependencies() {
    assert!(
        validate(
            PARALLEL,
            &mut [sample("a", "Check"), sample("b", " Check ")]
        )
        .is_err()
    );
    let a = sample("a", "Review files");
    let mut b = sample("b", "Review tests");
    b.depends_on.push("a".into());
    assert!(validate(SWARM, &mut [b.clone(), a.clone()]).is_err());
    assert!(validate(PARALLEL, &mut [a.clone(), b.clone()]).is_err());
    assert!(validate(SWARM, &mut [a, b]).is_ok());
}

// Synthetic executable identity and manually completed tasks. This test never
// discovers, invokes or spawns a provider, even when it is installed.
#[test]
fn approval_is_exact_single_use_and_task_data_is_session_private() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let store = Arc::new(Store::open(profile.path())?);
    let files = WorkspaceFiles::open(store.register_workspace(project.path())?)?;
    super::super::set_enabled(&store, super::super::Provider::Codex, true)?;
    let session: Arc<str> = "test-session".into();
    let owner = Owner::new(&store, &files, "test-actor", &session);
    let mut tasks = vec![
        sample("first", "Review files"),
        sample("second", "Review tests"),
    ];
    tasks[1].depends_on.push("first".into());
    validate(SWARM, &mut tasks)?;
    let mut request = Launch {
        kind: SWARM,
        tasks,
        executable: runner::Executable {
            path: profile.path().join("not-an-executable"),
            digest: "synthetic digest".into(),
        },
        approval: None,
    };
    let nonce = match ledger::reserve(&owner, &request) {
        Err(RuntimeError::ApprovalRequired(id)) => id,
        _ => panic!("worker must have a Desktop decision"),
    };
    crate::file_edit::decide(&store, uuid::Uuid::parse_str(&nonce).unwrap(), true)?;
    request.approval = Some(nonce);
    request.tasks[1].instruction.push('!');
    assert!(matches!(
        ledger::reserve(&owner, &request),
        Err(RuntimeError::Denied(_))
    ));
    request.tasks[1].instruction.pop();
    let other_session: Arc<str> = "other-session".into();
    let foreign = Owner::new(&store, &files, "test-actor", &other_session);
    assert!(matches!(
        ledger::reserve(&foreign, &request),
        Err(RuntimeError::Denied(_))
    ));
    let (group, created) = ledger::reserve(&owner, &request)?;
    assert!(created);
    let (replayed, created) = ledger::reserve(&owner, &request)?;
    assert!(!created);
    assert!(Arc::ptr_eq(&group, &replayed));
    assert_eq!(ledger::list(&foreign, false)?["tasks"], json!([]));
    assert_eq!(
        ledger::list(&owner, false)?["tasks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let id = group.snapshot(false)?["delegateId"]
        .as_str()
        .unwrap()
        .to_owned();
    let foreign_actor = Owner::new(&store, &files, "foreign-client", &session);
    assert!(ledger::group(&foreign_actor, &id).is_err());
    assert!(matches!(
        runner::dependencies(&group, &request.tasks[1])?,
        Phase::Queued
    ));
    group.tasks[0].begin()?;
    group.tasks[0].finish(Phase::Completed, Some("sample response".into()));
    assert!(matches!(
        runner::dependencies(&group, &request.tasks[1])?,
        Phase::Running
    ));
    assert_eq!(
        group.tasks[0].logs(1, 0)?["lines"][0]["text"],
        "sample response"
    );
    group.tasks[1].cancel()?;
    group.tasks[1].finish(Phase::Completed, Some("discarded".into()));
    assert_eq!(group.snapshot(true)?["state"], "cancelled");
    assert!(group.snapshot(true)?["tasks"][1].get("output").is_none());
    assert!(group.snapshot(false)?["tasks"][0].get("output").is_none());
    drop(session);
    assert!(!owner.alive());
    assert!(ledger::group(&owner, &id).is_err());
    Ok(())
}

#[test]
fn every_optional_family_maps_to_its_provider() {
    for tool in tools() {
        assert!(matches!(
            super::super::provider(tool.name.as_ref()),
            Some(super::super::Provider::Codex)
        ));
    }
    for name in [
        "office_convert",
        "office_visio",
        "office_contacts",
        "office_calendar",
        "office_tasks",
        "office_project",
        "office_access",
        "office_outlook",
        "office_publisher",
    ] {
        assert!(matches!(
            super::super::provider(name),
            Some(super::super::Provider::Office)
        ));
    }
    assert_eq!(
        CODEX_EXEC_ARGS,
        [
            "exec",
            "--sandbox",
            "read-only",
            "--ignore-user-config",
            "--ephemeral",
            "-"
        ]
    );
}

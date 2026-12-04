#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::{
    collections::HashSet,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use serde::Deserialize;
use slint::{ComponentHandle, ModelRc, RenderingState, SharedString, VecModel};

mod client;
mod ready;
slint::include_modules!();

#[derive(Deserialize)]
struct Fixture {
    projects: Vec<Project>,
    text: Text,
}

#[derive(Deserialize)]
struct Project {
    name: String,
    path: String,
}

#[derive(Deserialize)]
struct Text {
    th: CopyText,
    en: CopyText,
}

#[derive(Deserialize)]
struct ReleaseNotes {
    version: String,
    entries: ReleaseEntries,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseEntries {
    runtime: ReleaseNoteTranslation,
    tunnel: ReleaseNoteTranslation,
    windows_upgrade: ReleaseNoteTranslation,
    recovery: ReleaseNoteTranslation,
}

#[derive(Deserialize)]
struct ReleaseNoteTranslation {
    th: ReleaseNoteText,
    en: ReleaseNoteText,
}

#[derive(Deserialize)]
struct ReleaseNoteText {
    title: String,
    description: String,
}

impl ReleaseNotes {
    fn update(&self, window: &Dashboard, version: &str, thai: bool) {
        if version != self.version {
            window.set_whats_new(ModelRc::default());
            return;
        }
        let rows = [
            &self.entries.runtime,
            &self.entries.tunnel,
            &self.entries.windows_upgrade,
            &self.entries.recovery,
        ]
        .into_iter()
        .map(|entry| {
            let text = if thai { &entry.th } else { &entry.en };
            DataRow {
                title: text.title.as_str().into(),
                detail: text.description.as_str().into(),
                status: "".into(),
            }
        })
        .collect::<Vec<_>>();
        window.set_whats_new(ModelRc::new(VecModel::from(rows)));
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopyText {
    nav: Vec<String>,
    title: String,
    subtitle: String,
    agent: String,
    agent_detail: String,
    security: String,
    restricted: String,
    tunnel: String,
    tunnel_detail: String,
    projects: String,
    refresh: String,
    ready: String,
    offline: String,
}

fn apply_text(window: &Dashboard, text: &CopyText) {
    window.set_nav(ModelRc::new(VecModel::from(
        text.nav.iter().map(SharedString::from).collect::<Vec<_>>(),
    )));
    window.set_copy(Copy {
        title: text.title.as_str().into(),
        subtitle: text.subtitle.as_str().into(),
        agent: text.agent.as_str().into(),
        agent_detail: text.agent_detail.as_str().into(),
        security: text.security.as_str().into(),
        restricted: text.restricted.as_str().into(),
        tunnel: text.tunnel.as_str().into(),
        tunnel_detail: text.tunnel_detail.as_str().into(),
        projects: text.projects.as_str().into(),
        refresh: text.refresh.as_str().into(),
        ready: text.ready.as_str().into(),
        offline: text.offline.as_str().into(),
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fixture: Fixture = serde_json::from_str(include_str!("../fixture.json"))?;
    let text = Arc::new(fixture.text);
    let window = Dashboard::new()?;
    window.set_app_version(env!("CARGO_PKG_VERSION").into());
    apply_text(&window, &text.th);
    let launch = client::Launch::from_args(std::env::args_os().skip(1).collect())?;
    let worker = if let Some(launch) = launch {
        let notes = Arc::new(serde_json::from_str(include_str!(concat!(
            "../../../apps/desktop/src/renderer/features/release-notes/v",
            env!("CARGO_PKG_VERSION"),
            ".json",
        )))?);
        Some(connect_profile(&window, launch, text, notes)?)
    } else {
        window.set_projects(ModelRc::new(VecModel::from(
            fixture
                .projects
                .into_iter()
                .map(|project| ProjectRow {
                    name: project.name.into(),
                    path: project.path.into(),
                })
                .collect::<Vec<_>>(),
        )));
        let later = window.as_weak();
        window.on_change_language(move |thai| {
            if let Some(window) = later.upgrade() {
                apply_text(&window, if thai { &text.th } else { &text.en });
            }
        });
        None
    };

    if std::env::var_os("LNWJUD_PREVIEW_READY").is_some() {
        let mut first_frame = true;
        window
            .window()
            .set_rendering_notifier(move |state, _graphics: &_| {
                if matches!(state, RenderingState::AfterRendering) && first_frame {
                    ready::signal().expect("write the preview marker");
                    first_frame = false;
                }
            })?;
    }
    let result = window.run();
    drop(window);
    if let Some(worker) = worker {
        worker
            .join()
            .map_err(|_| std::io::Error::other("The desktop profile worker exited unexpectedly"))?;
    }
    result?;
    Ok(())
}

enum DesktopAction {
    Refresh,
    AddProject(String),
    SetProjectAccess {
        workspace: String,
        enabled: bool,
    },
    SetLanguage(bool),
    SetEngineeringEnabled(bool),
    SetOptionalProvider {
        provider: String,
        enabled: bool,
    },
    SetWatcher {
        enabled: bool,
        renew_pairing: bool,
    },
    OpenWatcherPairing,
    LoadPage {
        index: i32,
        workspace: String,
    },
    DecideApproval {
        id: String,
        allow: bool,
    },
    ToggleMcp(String),
    CheckTunnel(String),
    SaveTunnelPath {
        provider: String,
        path: Option<String>,
    },
    ConfigureOpenAi {
        id: String,
        key: String,
    },
    ToggleTunnel {
        workspace: String,
        provider: String,
        config: Option<String>,
    },
    ConfirmTunnelUpdate {
        approval: String,
        restart: bool,
    },
}

fn connect_profile(
    window: &Dashboard,
    launch: client::Launch,
    text: Arc<Text>,
    notes: Arc<ReleaseNotes>,
) -> std::io::Result<thread::JoinHandle<()>> {
    let (commands, events) = mpsc::sync_channel(24);
    let dashboard = window.as_weak();
    window.set_live_profile(true);
    let refresh = commands.clone();
    window.on_refresh(move || {
        let _ = refresh.try_send(DesktopAction::Refresh);
    });
    let projects = commands.clone();
    window.on_add_project(move |path| {
        let _ = projects.try_send(DesktopAction::AddProject(path.to_string()));
    });
    let access = commands.clone();
    window.on_set_project_access(move |id, enabled| {
        let _ = access.try_send(DesktopAction::SetProjectAccess {
            workspace: id.to_string(),
            enabled,
        });
    });
    let locale = commands.clone();
    window.on_change_language(move |thai| {
        let _ = locale.try_send(DesktopAction::SetLanguage(thai));
    });
    let engineering = commands.clone();
    window.on_set_engineering_enabled(move |enabled| {
        let _ = engineering.try_send(DesktopAction::SetEngineeringEnabled(enabled));
    });
    let optional = commands.clone();
    window.on_set_optional_provider(move |provider, enabled| {
        let _ = optional.try_send(DesktopAction::SetOptionalProvider {
            provider: provider.to_string(),
            enabled,
        });
    });
    let watcher = commands.clone();
    window.on_set_watcher(move |enabled, renew_pairing| {
        let _ = watcher.try_send(DesktopAction::SetWatcher {
            enabled,
            renew_pairing,
        });
    });
    let pairing = commands.clone();
    window.on_open_watcher_pairing(move || {
        let _ = pairing.try_send(DesktopAction::OpenWatcherPairing);
    });
    let pages = commands.clone();
    let view = window.as_weak();
    window.on_request_page(move |index, workspace| {
        if pages
            .try_send(DesktopAction::LoadPage {
                index,
                workspace: workspace.to_string(),
            })
            .is_ok()
            && let Some(window) = view.upgrade()
        {
            window.set_page_loading(true);
            window.set_page_rows(ModelRc::default());
            window.set_page_truncated(false);
            window.set_page_error("".into());
        }
    });
    let approvals = commands.clone();
    window.on_decide_approval(move |id, allow| {
        let _ = approvals.try_send(DesktopAction::DecideApproval {
            id: id.to_string(),
            allow,
        });
    });
    let controls = window.as_weak();
    let settings = commands.clone();
    window.on_save_tunnel_path(move |provider, manual, path| {
        let _ = settings.try_send(DesktopAction::SaveTunnelPath {
            provider: provider.to_string(),
            path: manual.then(|| path.to_string()),
        });
    });
    let checks = commands.clone();
    window.on_check_tunnel(move |provider| {
        let _ = checks.try_send(DesktopAction::CheckTunnel(provider.to_string()));
    });
    let configure = commands.clone();
    window.on_configure_openai(move |id, key| {
        let _ = configure.try_send(DesktopAction::ConfigureOpenAi {
            id: id.to_string(),
            key: key.to_string(),
        });
    });
    let tunnel = commands.clone();
    let tunnel_window = window.as_weak();
    window.on_toggle_tunnel(move |provider, config| {
        if let Some(window) = tunnel_window.upgrade() {
            let _ = tunnel.try_send(DesktopAction::ToggleTunnel {
                workspace: window.get_selected_project().to_string(),
                provider: provider.to_string(),
                config: (!config.is_empty()).then(|| config.to_string()),
            });
        }
    });
    let confirm = commands.clone();
    window.on_confirm_tunnel_update(move |approval, restart| {
        confirm
            .try_send(DesktopAction::ConfirmTunnelUpdate {
                approval: approval.to_string(),
                restart,
            })
            .is_ok()
    });
    window.on_toggle_mcp(move || {
        if let Some(window) = controls.upgrade()
            && commands
                .try_send(DesktopAction::ToggleMcp(
                    window.get_selected_project().to_string(),
                ))
                .is_ok()
        {
            window.set_mcp_pending(true);
        }
    });
    thread::Builder::new()
        .name("lnwjud-desktop-profile".to_owned())
        .spawn(move || {
            let mut client = client::DesktopClient::connect(launch);
            let mut action = DesktopAction::Refresh;
            let mut refresh_after = None;
            loop {
                if let DesktopAction::LoadPage { index, workspace } = action {
                    let result = load_page(&mut client, index, &workspace);
                    if dashboard
                        .upgrade_in_event_loop(move |window| {
                            if window.get_page() != index
                                || window.get_selected_project() != workspace.as_str()
                            {
                                return;
                            }
                            window.set_page_loading(false);
                            match result {
                                Ok(view) => {
                                    window.set_page_truncated(view.truncated);
                                    window.set_page_rows(ModelRc::new(VecModel::from(
                                        view.rows
                                            .into_iter()
                                            .map(|row| DataRow {
                                                title: row.title.into(),
                                                detail: row.detail.into(),
                                                status: row.status.into(),
                                            })
                                            .collect::<Vec<_>>(),
                                    )));
                                }
                                Err(error) => window.set_page_error(error.to_string().into()),
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                } else {
                    let result = match &mut client {
                        Ok(client) => match action {
                            DesktopAction::Refresh => client.snapshot(),
                            DesktopAction::AddProject(path) => client.add_project(path),
                            DesktopAction::SetProjectAccess { workspace, enabled } => {
                                client.set_project_access(workspace, enabled)
                            }
                            DesktopAction::SetLanguage(thai) => client.set_language(thai),
                            DesktopAction::SetEngineeringEnabled(enabled) => {
                                client.set_engineering_enabled(enabled)
                            }
                            DesktopAction::SetOptionalProvider { provider, enabled } => {
                                client.set_optional_provider(provider, enabled)
                            }
                            DesktopAction::SetWatcher {
                                enabled,
                                renew_pairing,
                            } => client.set_watcher(enabled, renew_pairing),
                            DesktopAction::OpenWatcherPairing => client.open_watcher_pairing(),
                            DesktopAction::LoadPage { .. } => unreachable!(),
                            DesktopAction::DecideApproval { id, allow } => {
                                client.decide_approval(&id, allow)
                            }
                            DesktopAction::ToggleMcp(workspace) => client.toggle_mcp(&workspace),
                            DesktopAction::CheckTunnel(provider) => {
                                client.watch_dependency(&provider)
                            }
                            DesktopAction::SaveTunnelPath { provider, path } => {
                                client.set_dependency_path(&provider, path)
                            }
                            DesktopAction::ConfigureOpenAi { id, key } => {
                                client.configure_openai(id, key)
                            }
                            DesktopAction::ToggleTunnel {
                                workspace,
                                provider,
                                config,
                            } => client.toggle_tunnel(&workspace, &provider, config),
                            DesktopAction::ConfirmTunnelUpdate { approval, restart } => {
                                client.confirm_tunnel_update(&approval, restart)
                            }
                        },
                        Err(error) => Err(std::io::Error::new(error.kind(), error.to_string())),
                    };
                    refresh_after = result.as_ref().ok().and_then(|snapshot| {
                        if snapshot.watcher.phase == "starting" {
                            Some(Duration::from_millis(500))
                        } else if snapshot
                            .tunnel
                            .as_ref()
                            .is_some_and(|tunnel| tunnel.phase.active())
                            || snapshot
                                .dependencies
                                .values()
                                .any(|state| matches!(state, client::DependencyState::Checking))
                        {
                            Some(Duration::from_secs(2))
                        } else if !snapshot.active_workspaces.is_empty() {
                            Some(Duration::from_secs(3))
                        } else if !snapshot.dependencies.is_empty() {
                            Some(Duration::from_secs(15))
                        } else {
                            None
                        }
                    });
                    let text = text.clone();
                    let notes = notes.clone();
                    if dashboard
                        .upgrade_in_event_loop(move |window| match result {
                            Ok(snapshot) => {
                                let thai = snapshot.locale != "en";
                                window.set_thai(thai);
                                apply_text(&window, if thai { &text.th } else { &text.en });
                                notes.update(&window, &snapshot.version, thai);
                                window.set_engineering_enabled(snapshot.engineering_enabled);
                                window.set_watcher_phase(snapshot.watcher.phase.as_str().into());
                                window.set_watcher_endpoint(
                                    snapshot
                                        .watcher
                                        .endpoint
                                        .as_deref()
                                        .unwrap_or_default()
                                        .into(),
                                );
                                window.set_optional_providers(ModelRc::new(VecModel::from(
                                    snapshot
                                        .optional_providers
                                        .iter()
                                        .map(|item| {
                                            let title = match item.provider.as_str() {
                                                "browser" => "Browser",
                                                "office" => "Office",
                                                "wsl" => "WSL",
                                                "codex" => "Codex",
                                                _ => item.provider.as_str(),
                                            };
                                            ProviderRow {
                                                key: item.provider.as_str().into(),
                                                title: title.into(),
                                                enabled: item.enabled,
                                                supported: item.supported,
                                            }
                                        })
                                        .collect::<Vec<_>>(),
                                )));
                                window
                                    .set_openai_tunnel(tunnel_settings(&snapshot, "tunnel_client"));
                                window.set_cloudflare_tunnel(tunnel_settings(
                                    &snapshot,
                                    "cloudflare",
                                ));
                                update_tunnel(&window, &snapshot);
                                let approvals = snapshot
                                    .pending_approvals
                                    .into_iter()
                                    .map(|approval| {
                                        let target = snapshot
                                            .workspaces
                                            .iter()
                                            .find(|workspace| workspace.id == approval.workspace_id)
                                            .map(|workspace| {
                                                std::path::Path::new(&workspace.root_path)
                                                    .join(&approval.target)
                                            })
                                            .map_or_else(
                                                || approval.target.clone(),
                                                |path| path.to_string_lossy().into_owned(),
                                            );
                                        let target = if approval.action == "write_file" {
                                            target
                                        } else {
                                            approval.target
                                        };
                                        ApprovalRow {
                                            id: approval.approval_id.into(),
                                            path: target.into(),
                                            codex: approval.action == "codex_run",
                                        }
                                    })
                                    .collect::<Vec<_>>();
                                window.set_approvals(ModelRc::new(VecModel::from(approvals)));
                                let live: HashSet<_> =
                                    snapshot.active_workspaces.into_iter().collect();
                                window.set_has_active_project(!live.is_empty());
                                window.set_mcp_running(snapshot.mcp_url.is_some());
                                window.set_mcp_pending(false);
                                let selected_id = window.get_selected_project();
                                let selected = snapshot
                                    .workspaces
                                    .iter()
                                    .find(|workspace| workspace.id == selected_id.as_str())
                                    .or_else(|| {
                                        snapshot
                                            .workspaces
                                            .iter()
                                            .find(|workspace| live.contains(&workspace.id))
                                    })
                                    .or_else(|| snapshot.workspaces.first());
                                if let Some(selected) = selected {
                                    if selected.id != selected_id.as_str() {
                                        window.set_selected_project(selected.id.as_str().into());
                                    }
                                    window.set_selected_project_name(
                                        selected.display_name.as_str().into(),
                                    );
                                } else {
                                    window.set_selected_project("".into());
                                    window.set_selected_project_name("".into());
                                }
                                window.set_registered_projects(ModelRc::new(VecModel::from(
                                    snapshot
                                        .workspaces
                                        .iter()
                                        .map(|workspace| ProjectAccessRow {
                                            id: workspace.id.as_str().into(),
                                            name: workspace.display_name.as_str().into(),
                                            path: workspace.root_path.as_str().into(),
                                            enabled: live.contains(&workspace.id),
                                        })
                                        .collect::<Vec<_>>(),
                                )));
                                let projects = snapshot
                                    .workspaces
                                    .into_iter()
                                    .filter(|workspace| live.contains(&workspace.id))
                                    .map(|workspace| ProjectRow {
                                        name: workspace.display_name.into(),
                                        path: workspace.root_path.into(),
                                    })
                                    .collect::<Vec<_>>();
                                window.set_projects(ModelRc::new(VecModel::from(projects)));
                                window.set_app_version(snapshot.version.into());
                                window.set_runtime_status("".into());
                            }
                            Err(error) => {
                                window.set_mcp_pending(false);
                                window.set_runtime_status(error.to_string().into());
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                action = if let Some(delay) = refresh_after {
                    match events.recv_timeout(delay) {
                        Ok(next) => next,
                        Err(mpsc::RecvTimeoutError::Timeout) => DesktopAction::Refresh,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    let Ok(next) = events.recv() else {
                        break;
                    };
                    next
                };
            }
        })
}

fn load_page(
    client: &mut std::io::Result<client::DesktopClient>,
    index: i32,
    workspace: &str,
) -> std::io::Result<client::PageView> {
    let page = match index {
        2 => "workflows",
        3 => "tools",
        4 => "git",
        5 => "workLog",
        6 => "live",
        8 => "doctor",
        _ => return Err(std::io::Error::other("The selected page has no data view")),
    };
    client
        .as_mut()
        .map_err(|error| std::io::Error::new(error.kind(), error.to_string()))?
        .page(page, workspace)
}

fn update_tunnel(window: &Dashboard, snapshot: &client::Snapshot) {
    use client::{TunnelPhase, TunnelUpdate};
    window.set_openai_tunnel_id(
        snapshot
            .openai_tunnel_id
            .as_deref()
            .unwrap_or_default()
            .into(),
    );
    let mut status = TunnelConnection::default();
    let mut confirmation = RestartConfirmation::default();
    if let Some(tunnel) = &snapshot.tunnel {
        status.provider = tunnel.provider.as_str().into();
        status.phase = tunnel.phase.label().into();
        status.active = tunnel.phase.active();
        if let TunnelPhase::Failed { code } = &tunnel.phase {
            status.code = code.as_str().into();
        }
        match &tunnel.update {
            Some(TunnelUpdate::RestartRequired { approval, from, to }) => {
                confirmation = RestartConfirmation {
                    approval: approval.as_str().into(),
                    from: from.as_str().into(),
                    to: to.as_str().into(),
                };
            }
            Some(TunnelUpdate::Deferred { version }) => {
                status.update = "deferred".into();
                status.version = version.as_str().into();
            }
            Some(TunnelUpdate::Restarted { version }) => {
                status.update = "restarted".into();
                status.version = version.as_str().into();
            }
            Some(TunnelUpdate::RolledBack { version, failed }) => {
                status.update = "rolledBack".into();
                status.version = version.as_str().into();
                status.failed_version = failed.as_str().into();
            }
            Some(TunnelUpdate::CheckFailed { code }) => {
                status.update = "checkFailed".into();
                status.code = code.as_str().into();
            }
            _ => (),
        }
    }
    window.set_tunnel_connection(status);
    window.set_restart_confirmation(confirmation);
}

fn tunnel_settings(snapshot: &client::Snapshot, provider: &str) -> TunnelSettings {
    let (manual, present, path) = match snapshot.dependency_settings.get(provider) {
        Some(client::DependencySetting::Manual { path, present }) => {
            (true, *present, path.as_str())
        }
        _ => (false, false, ""),
    };
    let (state, version) = match snapshot.dependencies.get(provider) {
        Some(client::DependencyState::Checking) => ("checking", ""),
        Some(client::DependencyState::Available {
            binding: client::RuntimeBinding::Auto { staged },
        }) => ("available", staged.version.as_str()),
        Some(client::DependencyState::RetryPending) => ("retry", ""),
        _ => ("", ""),
    };
    TunnelSettings {
        manual,
        present,
        path: path.into(),
        state: state.into(),
        version: version.into(),
    }
}

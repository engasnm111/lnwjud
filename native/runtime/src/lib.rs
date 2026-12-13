mod activity;
pub mod app_updates;
mod audit;
mod browser;
pub mod dependencies;
pub mod dependency_worker;
mod desktop_ext;
pub mod desktop_profile;
mod desktop_views;
pub mod engineering;
mod file_checkpoints;
mod file_edit;
pub mod files;
mod git;
pub mod goals;
pub mod host;
mod jobs;
pub mod mcp;
pub mod mcp_http;
pub mod migration;
mod mutation_gate;
mod optional_tools;
mod pdf;
mod process_activity;
mod process_logs;
mod process_metrics;
mod processes;
pub mod profile_ipc;
pub mod profiles;
mod remote_mcp;
mod search;
mod shell;
pub mod store;
mod tunnel_credentials;
mod tunnel_ownership;
pub mod tunnel_process;
mod tunnel_service;
pub mod tunnel_updates;
#[cfg(unix)]
mod unix_vault;
mod watcher;
#[cfg(windows)]
pub mod windows_deploy;
#[cfg(windows)]
pub mod windows_installations;
#[cfg(windows)]
pub mod windows_jobs;
#[cfg(windows)]
mod windows_process_authority;
#[cfg(windows)]
mod windows_process_tree;
#[cfg(windows)]
mod windows_processes;
#[cfg(windows)]
pub mod windows_secrets;
mod workflows;
mod workspace_tree;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, RuntimeError>;

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("{0}")]
    Input(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Denied(String),
    #[error("Approve this action in lnwjud and retry with its approval ID")]
    ApprovalRequired(String),
    #[error("{0}")]
    Conflict(String),
    #[error("A native runtime already owns this profile")]
    ProfileLocked,
    #[error("More than one legacy profile was found. Choose the profile to import.")]
    MultipleLegacyProfiles(Vec<profiles::LegacyProfileSummary>),
    #[cfg(windows)]
    #[error("{message}")]
    WindowsService {
        code: &'static str,
        message: &'static str,
    },
    #[error("{0}")]
    Limit(String),
    #[error("{message}")]
    WorkspaceRead {
        code: &'static str,
        message: &'static str,
    },
    #[error("File operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("State database operation failed: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("Could not download the runtime dependency: {0}")]
    Network(#[from] reqwest::Error),
    #[error("Runtime state is unavailable")]
    Unavailable,
}

impl RuntimeError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Input(_) => "INVALID_INPUT",
            Self::NotFound(_) => "NOT_FOUND",
            Self::Denied(_) => "PERMISSION_DENIED",
            Self::ApprovalRequired(_) => "APPROVAL_REQUIRED",
            Self::Conflict(_) | Self::ProfileLocked | Self::MultipleLegacyProfiles(_) => "CONFLICT",
            #[cfg(windows)]
            Self::WindowsService { code, .. } => code,
            Self::Limit(_) => "RESOURCE_LIMIT",
            Self::WorkspaceRead { code, .. } => code,
            Self::Network(_) => "NETWORK_ERROR",
            Self::Io(error) if error.kind() == std::io::ErrorKind::NotFound => "NOT_FOUND",
            Self::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                "PERMISSION_DENIED"
            }
            Self::Io(_) | Self::Database(_) | Self::Unavailable => "INTERNAL_ERROR",
        }
    }
}

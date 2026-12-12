use clap::{ArgGroup, Parser};
use lnwjud_runtime::{
    dependencies::{provision_cloudflared, provision_tunnel_client},
    desktop_profile,
    files::WorkspaceFiles,
    host::serve_desktop,
    mcp::McpHost,
    mcp_http,
    migration::stage_legacy_database,
    profile_ipc,
    profiles::{discover_legacy_profiles, stage_legacy_profile},
    store::Store,
};
use std::{error::Error, io::Read, net::SocketAddr, path::PathBuf, process::ExitCode};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(
    version,
    group(ArgGroup::new("operation").required(true).args([
        "mcp_stdio",
        "desktop_ipc",
        "listen",
        "stage_legacy_database",
        "stage_legacy_profile",
        "discover_legacy_profiles",
        "discover_windows_installations",
        "initialize_desktop_profile",
        "install_windows_payload",
        "remove_windows_desktop_payload",
        "prune_windows_release",
        "activate_windows_stdio",
        "restore_windows_stdio",
        "check_windows_install_idle",
        "stop_windows_install_processes",
        "clean_windows_legacy_update_cache",
        "describe_windows_containment",
        "verify_windows_containment",
        "install_windows_containment",
        "uninstall_windows_containment",
        "provision_cloudflared",
        "provision_tunnel_client",
        "cached_tunnel_client",
        "cached_cloudflared",
        "engineering_job",
        "engineering_review",
    ])),
)]
struct Args {
    #[arg(
        long = "data-path",
        env = "LNWJUD_DATA_PATH",
        required_unless_present_any = ["discover_legacy_profiles", "discover_windows_installations", "initialize_desktop_profile", "install_windows_payload", "remove_windows_desktop_payload", "prune_windows_release", "activate_windows_stdio", "restore_windows_stdio", "check_windows_install_idle", "stop_windows_install_processes", "clean_windows_legacy_update_cache", "describe_windows_containment", "verify_windows_containment", "install_windows_containment", "uninstall_windows_containment", "mcp_stdio"]
    )]
    data_path: Option<PathBuf>,
    #[arg(long, env = "LNWJUD_WORKSPACE")]
    workspace: Option<PathBuf>,
    #[arg(long)]
    mcp_stdio: bool,
    #[cfg(windows)]
    #[arg(long, hide = true, requires = "mcp_stdio", conflicts_with_all = ["native_profile_root", "legacy_profile_source", "legacy_tunnel_profile"])]
    portable_root: Option<PathBuf>,
    #[arg(long)]
    desktop_ipc: bool,
    #[arg(long, requires_all = ["http_token_file", "workspace"])]
    listen: Option<SocketAddr>,
    #[arg(long, requires = "listen")]
    http_token_file: Option<PathBuf>,
    #[arg(long, value_name = "LEGACY_DB")]
    stage_legacy_database: Option<PathBuf>,
    #[arg(long, value_name = "LEGACY_PROFILE")]
    stage_legacy_profile: Option<PathBuf>,
    #[arg(long, value_name = "LEGACY_TUNNEL_DIR", requires = "operation")]
    legacy_tunnel_profile: Option<PathBuf>,
    #[arg(long)]
    discover_legacy_profiles: bool,
    #[arg(long)]
    discover_windows_installations: bool,
    #[arg(long)]
    initialize_desktop_profile: bool,
    #[arg(long)]
    native_profile_root: Option<PathBuf>,
    #[arg(long)]
    legacy_profile_source: Option<PathBuf>,
    #[arg(long, requires_all = ["install_root", "release_id", "runtime_sha", "desktop_sha"])]
    install_windows_payload: Option<PathBuf>,
    #[arg(long, requires = "install_windows_payload")]
    install_root: Option<PathBuf>,
    #[arg(long)]
    release_id: Option<String>,
    #[arg(long, requires = "install_windows_payload")]
    runtime_sha: Option<String>,
    #[arg(long, requires = "install_windows_payload")]
    desktop_sha: Option<String>,
    #[arg(long, requires_all = ["release_id", "manifest_sha"])]
    remove_windows_desktop_payload: Option<PathBuf>,
    #[arg(long, requires = "remove_windows_desktop_payload")]
    manifest_sha: Option<String>,
    #[arg(long, requires = "release_id")]
    prune_windows_release: Option<PathBuf>,
    #[arg(long, requires = "release_id")]
    activate_windows_stdio: Option<PathBuf>,
    #[arg(long)]
    restore_windows_stdio: Option<PathBuf>,
    #[arg(long)]
    check_windows_install_idle: Option<PathBuf>,
    #[arg(long, value_name = "INSTALL_ROOT")]
    stop_windows_install_processes: Option<PathBuf>,
    #[arg(long)]
    clean_windows_legacy_update_cache: bool,
    #[arg(long)]
    describe_windows_containment: bool,
    #[arg(long)]
    verify_windows_containment: Option<PathBuf>,
    #[arg(long, requires = "containment_source")]
    install_windows_containment: Option<PathBuf>,
    #[arg(long, requires = "install_windows_containment")]
    containment_source: Option<PathBuf>,
    #[arg(long)]
    uninstall_windows_containment: Option<PathBuf>,
    #[arg(long, requires = "discover_legacy_profiles")]
    legacy_profile_path: Vec<PathBuf>,
    #[arg(long)]
    provision_cloudflared: bool,
    #[arg(long)]
    provision_tunnel_client: bool,
    #[arg(long)]
    cached_tunnel_client: bool,
    #[arg(long)]
    cached_cloudflared: bool,
    #[arg(long)]
    cached_release: Option<String>,
    #[arg(long, requires = "workspace")]
    engineering_job: bool,
    #[arg(long, requires = "workspace")]
    engineering_review: bool,
}

#[tokio::main(worker_threads = 2)]
async fn main() -> ExitCode {
    if let Err(error) = run(Args::parse()).await {
        eprintln!("lnwjud: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(args: Args) -> Result<(), Box<dyn Error>> {
    if args.describe_windows_containment {
        #[cfg(windows)]
        {
            let pin = lnwjud_runtime::windows_deploy::bundled_service_pin();
            println!("{}", serde_json::to_string(&pin)?);
            return Ok(());
        }
        #[cfg(not(windows))]
        return Err("Windows containment metadata requires Windows".into());
    }
    if let Some(source) = args.verify_windows_containment {
        #[cfg(windows)]
        {
            lnwjud_runtime::windows_deploy::verify_service_payload(&source)?;
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = source;
            return Err("Windows containment verification requires Windows".into());
        }
    }
    if let Some(root) = args
        .install_windows_containment
        .or(args.uninstall_windows_containment)
    {
        #[cfg(windows)]
        {
            lnwjud_runtime::windows_deploy::configure_service(
                &root,
                args.containment_source.as_deref(),
            )?;
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            return Err("Windows containment setup requires Windows".into());
        }
    }
    if (args.native_profile_root.is_some() || args.legacy_profile_source.is_some())
        && !(args.initialize_desktop_profile || args.mcp_stdio)
    {
        return Err("Select profile initialization or MCP STDIO to use a profile option".into());
    }
    if let Some(root) = args.remove_windows_desktop_payload {
        #[cfg(windows)]
        {
            lnwjud_runtime::windows_deploy::remove_desktop_payload(
                &root,
                &args.release_id.ok_or("Missing release identity")?,
                &args.manifest_sha.ok_or("Missing desktop manifest digest")?,
            )?;
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            return Err("Removing an installed Windows desktop requires Windows".into());
        }
    }
    if let Some(root) = args.prune_windows_release {
        #[cfg(windows)]
        {
            lnwjud_runtime::windows_deploy::prune_release(
                &root,
                &args.release_id.ok_or("Missing release identity")?,
            )?;
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            return Err("Pruning an installed Windows release requires Windows".into());
        }
    }
    if let Some(payload) = args.install_windows_payload {
        #[cfg(windows)]
        {
            let release = lnwjud_runtime::windows_deploy::install(
                &payload,
                &args.install_root.ok_or("Missing install path")?,
                &args.release_id.ok_or("Missing release identifier")?,
                &args.runtime_sha.ok_or("Missing runtime SHA-256")?,
                &args.desktop_sha.ok_or("Missing desktop SHA-256")?,
            )?;
            println!("{}", serde_json::to_string(&release)?);
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = payload;
            return Err("Windows payload installation requires Windows".into());
        }
    }
    if let Some(root) = args.activate_windows_stdio {
        #[cfg(windows)]
        {
            lnwjud_runtime::windows_deploy::activate_stdio(
                &root,
                &args.release_id.ok_or("Missing release identifier")?,
            )?;
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            return Err("This launcher operation requires Windows".into());
        }
    }
    if let Some(root) = args.restore_windows_stdio {
        #[cfg(windows)]
        {
            lnwjud_runtime::windows_deploy::restore_stdio(&root)?;
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            return Err("This launcher operation requires Windows".into());
        }
    }
    if let Some(root) = args.stop_windows_install_processes {
        #[cfg(windows)]
        {
            let stopped = lnwjud_runtime::windows_deploy::stop_running(&root)?;
            println!("{stopped}");
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            return Err("Stopping installed lnwjud processes is supported on Windows only".into());
        }
    }
    if let Some(root) = args.check_windows_install_idle {
        #[cfg(windows)]
        {
            lnwjud_runtime::windows_deploy::require_idle(&root)?;
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            return Err("Windows installation liveness requires Windows".into());
        }
    }
    if args.clean_windows_legacy_update_cache {
        #[cfg(windows)]
        {
            let result = lnwjud_runtime::windows_deploy::clean_legacy_update_cache()?;
            println!("{}", serde_json::to_string(&result)?);
            return Ok(());
        }
        #[cfg(not(windows))]
        return Err("Legacy Windows cache cleanup requires Windows".into());
    }
    if args.discover_windows_installations {
        #[cfg(windows)]
        {
            let installations =
                lnwjud_runtime::windows_installations::discover_windows_installations()?;
            println!("{}", serde_json::to_string(&installations)?);
            return Ok(());
        }
        #[cfg(not(windows))]
        return Err("Windows installation discovery requires a Windows host".into());
    }
    if args.discover_legacy_profiles {
        let candidates = discover_legacy_profiles(&args.legacy_profile_path)?;
        println!("{}", serde_json::to_string(&candidates)?);
        return Ok(());
    }
    if args.initialize_desktop_profile {
        let root = match args.native_profile_root {
            Some(root) => root,
            None => desktop_profile::default_root()?,
        };
        let active = desktop_profile::initialize(
            &root,
            args.legacy_profile_source.as_deref(),
            args.legacy_tunnel_profile.as_deref(),
        )?;
        println!("{}", serde_json::to_string(&active)?);
        return Ok(());
    }
    if args.legacy_tunnel_profile.is_some()
        && !(args.stage_legacy_profile.is_some() || args.mcp_stdio)
    {
        return Err("Select profile migration before specifying a legacy tunnel folder".into());
    }
    if args.mcp_stdio {
        #[cfg(windows)]
        if let Some(root) = &args.portable_root
            && args.data_path.is_none()
        {
            let data = desktop_profile::initialize_windows_portable(root)?.data_path;
            return profile_ipc::serve_stdio(&data, args.workspace.as_deref()).await;
        }
        let data = desktop_profile::stdio_data_path(
            args.data_path,
            args.native_profile_root,
            args.legacy_profile_source.as_deref(),
            args.legacy_tunnel_profile.as_deref(),
        )?;
        return profile_ipc::serve_stdio(&data, args.workspace.as_deref()).await;
    }
    let data_path = args.data_path.ok_or("A data path is required")?;
    if args.engineering_review {
        let workspace = args.workspace.ok_or("Select the registered workspace")?;
        let result = lnwjud_runtime::engineering::record_local_review(
            &data_path,
            &workspace,
            std::io::stdin(),
        )?;
        println!("{}", serde_json::to_string(&result)?);
        return Ok(());
    }
    if args.engineering_job {
        #[cfg(windows)]
        {
            let workspace = args.workspace.ok_or("Select the registered workspace")?;
            let result =
                lnwjud_runtime::windows_jobs::handle(&data_path, &workspace, std::io::stdin())
                    .await?;
            println!("{}", serde_json::to_string(&result)?);
            return Ok(());
        }
        #[cfg(not(windows))]
        return Err("The contained job provider for this operating system is unavailable".into());
    }
    if args.desktop_ipc {
        serve_desktop(&data_path, tokio::io::stdin(), tokio::io::stdout()).await?;
        return Ok(());
    }
    if let Some(source) = args.stage_legacy_profile {
        let summary =
            stage_legacy_profile(&source, &data_path, args.legacy_tunnel_profile.as_deref())?;
        println!("{}", serde_json::to_string(&summary)?);
        return Ok(());
    }
    if let Some(source) = args.stage_legacy_database {
        let summary = stage_legacy_database(&source, &data_path)?;
        println!("{}", serde_json::to_string(&summary)?);
        return Ok(());
    }
    if args.provision_cloudflared {
        let dependency = provision_cloudflared(&data_path).await?;
        println!("{}", serde_json::to_string(&dependency)?);
        return Ok(());
    }
    if args.provision_tunnel_client {
        let dependency = provision_tunnel_client(&data_path).await?;
        println!("{}", serde_json::to_string(&dependency)?);
        return Ok(());
    }
    if args.cached_tunnel_client || args.cached_cloudflared {
        let dependency = if args.cached_tunnel_client {
            lnwjud_runtime::dependencies::cached_tunnel_client(
                &data_path,
                args.cached_release.as_deref(),
            )?
        } else {
            lnwjud_runtime::dependencies::cached_cloudflared(
                &data_path,
                args.cached_release.as_deref(),
            )?
        };
        println!("{}", serde_json::to_string(&dependency)?);
        return Ok(());
    }
    let workspace_path = args.workspace.ok_or("A workspace is required")?;
    let store = Store::open(&data_path)?;
    let workspace = store.register_workspace(&workspace_path)?;
    let host = McpHost::new(WorkspaceFiles::open(workspace)?, store, "native-loopback");

    if let (Some(address), Some(token_file)) = (args.listen, args.http_token_file) {
        serve_http(host, address, token_file).await?;
    }
    Ok(())
}

async fn serve_http(
    host: McpHost,
    address: SocketAddr,
    token_file: PathBuf,
) -> Result<(), Box<dyn Error>> {
    if !address.ip().is_loopback() {
        return Err("The native MCP listener must bind to a loopback address".into());
    }

    let mut token = String::new();
    std::fs::File::open(token_file)?
        .take(515)
        .read_to_string(&mut token)?;
    if token.len() > 514 {
        return Err("The HTTP access token file is too large".into());
    }
    let digest = mcp_http::token_digest(token.trim())?;
    let listener = TcpListener::bind(address).await?;
    let listening_at = listener.local_addr()?;
    eprintln!("lnwjud MCP listening at http://{listening_at}/mcp");
    mcp_http::serve(listener, host, digest, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn prune_windows_release_is_a_standalone_operation() {
        let root = r"C:\Program Files\lnwjud";
        let release = "6.0.7-cf79fb8db5fe-74c8965af782";
        let command = [
            "lnwjud-runtime.exe",
            "--prune-windows-release",
            root,
            "--release-id",
            release,
        ];
        let args = Args::try_parse_from(command).unwrap();
        assert_eq!(args.prune_windows_release, Some(PathBuf::from(root)));
        assert_eq!(args.release_id.as_deref(), Some(release));

        assert!(
            Args::try_parse_from(&command[..3])
                .is_err_and(|err| err.kind() == ErrorKind::MissingRequiredArgument)
        );
        let conflicting = command
            .into_iter()
            .chain(["--discover-windows-installations"]);
        assert!(
            Args::try_parse_from(conflicting)
                .is_err_and(|err| err.kind() == ErrorKind::ArgumentConflict)
        );
    }
}

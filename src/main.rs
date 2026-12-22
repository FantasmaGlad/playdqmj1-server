use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;

use playdqmj1_server::config::{REVISION, VERSION, information};
use playdqmj1_server::server::notify::Notifier;
use playdqmj1_server::{LoadedRules, ServerConfig, ServerError, ServerInstance};
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match information(&args) {
        Some(text) => match writeln!(std::io::stdout(), "{text}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        None => serve(args),
    }
}

#[tokio::main]
async fn serve(args: Vec<OsString>) -> ExitCode {
    init_logging();
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "server exited with error");
            ExitCode::FAILURE
        }
    }
}

fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .try_init();
}

async fn run(args: Vec<OsString>) -> Result<(), ServerError> {
    let config = ServerConfig::from_env_and_args(args)?;
    let rules = match &config.data_dir {
        Some(dir) => LoadedRules::from_dir(dir)?,
        None => {
            return Err(ServerError::Config(
                "missing --data-dir or PLAYDQMJ1_DATA_DIR for battle tables".to_string(),
            ));
        }
    };
    let bind = config.bind_addr;
    let trusted_proxy = config.trusted_proxy;
    let instance = ServerInstance::start(config, rules).await?;
    tracing::info!(
        version = VERSION,
        revision = REVISION,
        addr = %instance.local_addr(),
        configured = %bind,
        admin_addr = %instance.admin_addr(),
        trusted_proxy = trusted_proxy.map(tracing::field::display),
        "playdqmj1-server listening"
    );
    let manager = Notifier::from_env();
    manager.ready();
    manager.supervise(wait_shutdown_signal()).await;
    tracing::info!("shutdown signal received");
    manager.stopping();
    manager.supervise(instance.shutdown()).await
}

#[cfg(unix)]
async fn wait_shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut sigterm) = signal(SignalKind::terminate()) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
    }
}

#[cfg(not(unix))]
async fn wait_shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

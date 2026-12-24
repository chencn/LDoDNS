//! Command-line interface and GUI dispatch.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use ldodns_core::config::AppConfig;
use ldodns_platform::autostart;
use ldodns_service as service;

/// LDoDNS command-line arguments.
#[derive(Debug, Parser)]
#[command(name = "ldodns", about = "LDoDNS — Linux.do 安全 DNS 加速器")]
pub struct Cli {
    /// Use an explicit config file instead of %ProgramData%\LDoDNS\ldodns.toml.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Start acceleration immediately after opening the GUI (used by autostart).
    #[arg(long)]
    pub autostart: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Supported CLI subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    Gui,
    InitConfig,
    Setup,
    Run,
    Start,
    Stop,
    Status,
    CleanHosts,
    ApplyHosts,
    BackupHosts,
    RestoreHosts,
    UninstallCert,
    Cleanup,
    EnableAutostart,
    DisableAutostart,
    #[command(hide = true)]
    ConfigJson,
    #[command(hide = true)]
    HelperStart,
    #[command(hide = true)]
    HelperStop,
    #[command(hide = true)]
    Daemon,
}

/// Dispatch CLI commands or launch the GUI.
pub fn run(cli: Cli) -> Result<()> {
    let auto_start = cli.autostart;
    match cli.command {
        None | Some(Command::Gui) => crate::app::run(cli.config, auto_start),
        Some(Command::InitConfig) => {
            let path = service::init_config(cli.config)?;
            println!("config ready: {}", path.display());
            Ok(())
        }
        Some(Command::Setup) => {
            service::setup(cli.config)?;
            println!("setup complete");
            Ok(())
        }
        Some(Command::Run) => run_async(service::run_foreground(cli.config, false)),
        Some(Command::Start) => run_async(service::run_foreground(cli.config, true)),
        Some(Command::Stop) | Some(Command::HelperStop) => {
            service::helper_stop(cli.config)?;
            println!("service stopped");
            Ok(())
        }
        Some(Command::Status) => {
            let status = service::status(cli.config)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            Ok(())
        }
        Some(Command::CleanHosts) => {
            service::clean_hosts(cli.config)?;
            println!("hosts cleaned");
            Ok(())
        }
        Some(Command::ApplyHosts) => {
            service::apply_hosts_only(cli.config)?;
            println!("hosts applied");
            Ok(())
        }
        Some(Command::BackupHosts) => {
            service::backup_hosts(cli.config)?;
            println!("hosts backup ready");
            Ok(())
        }
        Some(Command::RestoreHosts) => {
            service::restore_hosts(cli.config)?;
            println!("hosts restored");
            Ok(())
        }
        Some(Command::UninstallCert) => {
            service::uninstall_certificate(cli.config)?;
            println!("certificate removed");
            Ok(())
        }
        Some(Command::Cleanup) => {
            service::cleanup(cli.config)?;
            println!("cleanup complete");
            Ok(())
        }
        Some(Command::EnableAutostart) => {
            let config_path = service::init_config(cli.config)?;
            autostart::enable(&config_path)?;
            println!("autostart enabled");
            Ok(())
        }
        Some(Command::DisableAutostart) => {
            autostart::disable()?;
            println!("autostart disabled");
            Ok(())
        }
        Some(Command::ConfigJson) => {
            let paths = service::resolve_paths(cli.config)?;
            let config = AppConfig::load_or_create(&paths.config_path)?;
            println!("{}", serde_json::to_string_pretty(&config)?);
            Ok(())
        }
        Some(Command::HelperStart) => {
            service::helper_start(cli.config)?;
            println!("service started");
            Ok(())
        }
        Some(Command::Daemon) => run_async(service::run_foreground(cli.config, false)),
    }
}

fn run_async<F>(future: F) -> Result<()>
where
    F: std::future::Future<Output = Result<()>>,
{
    tokio::runtime::Builder::new_multi_thread()
        // 个人本地 DNS 代理不需要占满所有核心；限制为 2 个工作线程，显著降低守护进程常驻内存。
        .worker_threads(2)
        .thread_name("ldodns-worker")
        .enable_all()
        .build()?
        .block_on(future)
}

//! LDoDNS application library: CLI dispatch and cpui GUI.

#![allow(missing_docs, clippy::missing_errors_doc)]
pub mod app;
pub mod cli;

use anyhow::Result;
use clap::Parser;

/// Parse command-line arguments and run LDoDNS.
pub fn run() -> Result<()> {
    let cli = cli::Cli::parse();
    let is_cli = !matches!(cli.command, None | Some(cli::Command::Gui));
    if is_cli {
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        ldodns_platform::prepare_windows_cli_stdio(&args);
    }
    cli::run(cli)
}

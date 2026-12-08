//! gelato: a fast, tidy, Scoop-compatible package manager for Windows.

mod bucket;
mod cache;
mod cli;
mod commands;
mod config;
mod ctx;
mod download;
mod env;
mod extract;
mod hash;
mod http;
mod install;
mod installed;
mod known;
mod layout;
mod leftovers;
mod link;
mod lookup;
mod manifest;
mod mismatch;
mod msi;
mod output;
mod schedule;
mod script;
mod selfupdate;
mod sys;
mod version;
mod writer;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::Cli;

// `.cargo/config.toml` links the C runtime statically. Without it the exe needs
// VCRUNTIME140.dll, which Windows doesn't ship, and fails to start (STATUS_DLL_NOT_FOUND).
#[cfg(target_env = "msvc")]
const _: () = assert!(
    cfg!(target_feature = "crt-static"),
    "build with +crt-static"
);

fn main() -> ExitCode {
    let cli = Cli::parse();
    output::set_verbosity(cli.quiet, cli.verbose);
    let result = commands::run(cli);
    env::announce_changes();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            output::error(&err);
            ExitCode::FAILURE
        }
    }
}

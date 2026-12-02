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
mod layout;
mod link;
mod lookup;
mod manifest;
mod output;
mod script;
mod selfupdate;
mod sys;
mod version;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();
    output::set_verbosity(cli.quiet, cli.verbose);
    match commands::run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            output::error(&err);
            ExitCode::FAILURE
        }
    }
}

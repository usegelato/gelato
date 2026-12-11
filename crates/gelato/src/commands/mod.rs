//! One module per command; `run` dispatches.

mod bucket;
mod cache;
mod checkup;
mod cleanup;
mod completions;
mod config;
mod export;
mod info;
mod install;
mod list;
mod query;
mod reset;
mod search;
mod setup;
mod shim;
mod status;
mod update;

use anyhow::Result;
use owo_colors::OwoColorize;

use crate::cli::{Cli, Command};
use crate::ctx::Ctx;
use crate::installed::Installed;

pub fn run(cli: Cli) -> Result<()> {
    crate::selfupdate::remove_leftovers();
    let ctx = Ctx::new()?;
    match cli.command {
        Command::Bucket(command) => bucket::run(&ctx, command),
        Command::Cache { command } => cache::run(&ctx, command),
        Command::Cat { app } => query::cat(&ctx, &app),
        Command::Checkup => checkup::run(&ctx),
        Command::Cleanup { apps, all, cache } => cleanup::run(&ctx, &apps, all, cache),
        Command::Completions { shell } => {
            completions::run(shell);
            Ok(())
        }
        Command::Config { name, value } => config::run(&ctx, name.as_deref(), value),
        Command::Depends { app } => query::depends(&ctx, &app),
        Command::Download { apps, force, fetch } => install::download(&ctx, &apps, force, &fetch),
        Command::Export { config } => export::export(&ctx, config),
        Command::Hold { apps } => query::hold(&ctx, &apps, true),
        Command::Home { app } => query::home(&ctx, &app),
        Command::Import { file } => export::import(&ctx, &file),
        Command::Info { app, json } => info::run(&ctx, &app, json.json),
        Command::Install {
            apps,
            independent,
            fetch,
        } => install::install(&ctx, &apps, independent, &fetch),
        Command::List { query, json } => list::run(&ctx, query.as_deref(), json.json),
        Command::Prefix { app } => query::prefix(&ctx, &app),
        Command::Reset { apps } => reset::run(&ctx, &apps),
        Command::Rollback { apps } => update::rollback(&ctx, &apps),
        Command::Search { query, json } => search::run(&ctx, query.as_deref(), json.json),
        Command::Setup => setup::run(&ctx),
        Command::ExpandMsi { msi, target } => crate::msi::extract(&msi, &target),
        Command::Shim(command) => shim::run(&ctx, command),
        Command::Status { local, json } => status::run(&ctx, local, json.json),
        Command::Unhold { apps } => query::hold(&ctx, &apps, false),
        Command::Uninstall { apps, purge, yes } => install::uninstall(&ctx, &apps, purge, yes),
        Command::Update {
            apps,
            all,
            force,
            independent,
            no_cache,
            skip_hash_check,
            scheduled,
        } => {
            let options = crate::install::Options {
                use_cache: !no_cache,
                check_hash: !skip_hash_check,
                independent,
                arch: None,
            };
            update::run(&ctx, &apps, all, force, scheduled, options)
        }
        Command::Which { command, json } => query::which(&ctx, &command, json.json),
    }
}

/// Installed apps named by `names`; `*` (or `all`) means every installed app.
fn installed_apps(ctx: &Ctx, names: &[String], all: bool) -> Result<Vec<Installed>> {
    if all || names.iter().any(|n| n == "*") {
        return Installed::all(&ctx.layout);
    }
    names
        .iter()
        .map(|name| Installed::get(&ctx.layout, name))
        .collect()
}

/// Prints rows as aligned columns on stdout, with a bold header.
fn table(headers: &[&str], rows: &[Vec<String>]) {
    print_table(headers, rows, false);
}

/// [`table`] with the last column dimmed, for details of lesser importance such as links.
fn table_dim_last(headers: &[&str], rows: &[Vec<String>]) {
    print_table(headers, rows, true);
}

fn print_table(headers: &[&str], rows: &[Vec<String>], dim_last: bool) {
    let widths: Vec<usize> = (0..headers.len())
        .map(|i| {
            rows.iter()
                .map(|r| r.get(i).map_or(0, |c| c.chars().count()))
                .chain([headers[i].len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |cells: Vec<String>| {
        let padded: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect();
        padded.join("  ").trim_end().to_owned()
    };
    anstream::println!(
        "{}",
        line(headers.iter().map(|h| (*h).to_owned()).collect()).bold()
    );
    for row in rows {
        match row.split_last() {
            Some((last, rest)) if dim_last && !last.is_empty() => {
                // Pad every column before it, even empty ones, so it lines up.
                let padded: Vec<String> = rest
                    .iter()
                    .zip(&widths)
                    .map(|(c, w)| format!("{c:<w$}"))
                    .collect();
                anstream::println!("{}  {}", padded.join("  "), last.dimmed());
            }
            _ => anstream::println!("{}", line(row.clone())),
        }
    }
}

/// Prints `value` as pretty JSON on stdout: what `--json` shows.
fn print_json(value: &impl serde::Serialize) -> Result<()> {
    anstream::println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// `2026-12-02 17:50`, local time.
fn format_time(time: jiff::Timestamp) -> String {
    time.to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

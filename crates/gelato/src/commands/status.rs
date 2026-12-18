use std::collections::HashSet;

use anyhow::Result;
use serde::Serialize;

use crate::ctx::Ctx;
use crate::installed::Installed;
use crate::lookup;
use crate::output;
use crate::version;

/// An app that needs attention, as `status --json` shows it.
#[derive(Serialize)]
struct Row {
    name: String,
    installed: String,
    /// The bucket's version; `None` when the manifest is gone.
    latest: Option<String>,
    outdated: bool,
    missing_dependencies: Vec<String>,
    held: bool,
    /// Where to read what changed, for an outdated app.
    release_notes: Option<String>,
}

/// `status`: installed apps with updates, missing dependencies or a vanished manifest.
pub fn run(ctx: &Ctx, local: bool, json: bool) -> Result<()> {
    if !local {
        let _lock = ctx.layout.lock()?;
        super::update::update_self_and_buckets(ctx, false)?;
    }
    let installed = Installed::all(&ctx.layout)?;
    let installed_names: HashSet<String> = installed
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect();
    let mut cache = lookup::Cache::new(ctx);
    let mut rows = Vec::new();
    for app in &installed {
        let latest = cache.latest(app).ok();
        let missing: Vec<String> = app
            .manifest
            .depends
            .iter()
            .filter(|dep| {
                let name = lookup::Query::parse(dep).map_or_else(|_| (*dep).clone(), |q| q.name());
                !installed_names.contains(&name.to_ascii_lowercase())
            })
            .cloned()
            .collect();
        let outdated = latest
            .as_ref()
            .is_some_and(|l| version::is_newer(&l.version, app.version()));
        if outdated || !missing.is_empty() || app.info.hold || latest.is_none() {
            let (latest, release_notes) = match latest {
                Some(latest) => {
                    let release_notes = if outdated {
                        latest.release_notes()
                    } else {
                        None
                    };
                    (Some(latest.version), release_notes)
                }
                None => (None, None),
            };
            rows.push(Row {
                name: app.name.clone(),
                installed: app.version().to_owned(),
                latest,
                outdated,
                missing_dependencies: missing,
                held: app.info.hold,
                release_notes,
            });
        }
    }
    if json {
        return super::print_json(&rows);
    }
    if rows.is_empty() {
        output::info("Everything is up to date");
        return Ok(());
    }
    let notes = rows.iter().any(|row| row.release_notes.is_some());
    let cells: Vec<Vec<String>> = rows
        .into_iter()
        .map(|row| {
            let mut info = Vec::new();
            if row.latest.is_none() {
                info.push("Manifest removed");
            }
            if row.held {
                info.push("Held");
            }
            let mut cells = vec![
                row.name,
                row.installed,
                row.latest.unwrap_or_default(),
                row.missing_dependencies.join(" | "),
                info.join(", "),
            ];
            if notes {
                cells.push(row.release_notes.unwrap_or_default());
            }
            cells
        })
        .collect();
    let mut headers = vec![
        "Name",
        "Installed",
        "Latest",
        "Missing dependencies",
        "Info",
    ];
    if notes {
        headers.push("Release notes");
        super::table_dim_last(&headers, &cells);
    } else {
        super::table(&headers, &cells);
    }
    Ok(())
}

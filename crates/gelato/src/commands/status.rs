use std::collections::HashSet;

use anyhow::Result;

use crate::ctx::Ctx;
use crate::installed::Installed;
use crate::lookup;
use crate::output;
use crate::version;

/// `status`: installed apps with updates, missing dependencies or a vanished manifest.
pub fn run(ctx: &Ctx, local: bool) -> Result<()> {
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
        let mut info = Vec::new();
        let (latest, notes) = if let Ok(latest) = cache.latest(app) {
            (latest.version, latest.release_notes)
        } else {
            info.push("Manifest removed".to_owned());
            (String::new(), None)
        };
        if app.info.hold {
            info.push("Held".to_owned());
        }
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
        let outdated = !latest.is_empty() && version::is_newer(&latest, app.version());
        if outdated || !missing.is_empty() || !info.is_empty() {
            rows.push(vec![
                app.name.clone(),
                app.version().to_owned(),
                latest,
                missing.join(" | "),
                info.join(", "),
                // Where to read what changed, for apps with an update.
                notes.filter(|_| outdated).unwrap_or_default(),
            ]);
        }
    }
    if rows.is_empty() {
        output::info("Everything is up to date");
        return Ok(());
    }
    let mut headers = vec![
        "Name",
        "Installed",
        "Latest",
        "Missing dependencies",
        "Info",
    ];
    if rows.iter().any(|row| !row[5].is_empty()) {
        headers.push("Release notes");
        super::table_dim_last(&headers, &rows);
    } else {
        for row in &mut rows {
            row.pop();
        }
        super::table(&headers, &rows);
    }
    Ok(())
}

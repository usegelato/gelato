use anyhow::Result;
use serde::Serialize;

use crate::ctx::Ctx;
use crate::installed::Installed;

/// One installed app, as `list --json` shows it.
#[derive(Serialize)]
struct Row {
    name: String,
    version: String,
    source: String,
    /// When it was installed or last updated (RFC 3339).
    updated: Option<String>,
    held: bool,
    /// Installed only because other apps need it.
    dependency: bool,
}

pub fn run(ctx: &Ctx, query: Option<&str>, json: bool) -> Result<()> {
    let pattern = query
        .map(|q| regex::RegexBuilder::new(q).case_insensitive(true).build())
        .transpose()?;
    let apps: Vec<Installed> = Installed::all(&ctx.layout)?
        .into_iter()
        .filter(|app| pattern.as_ref().is_none_or(|p| p.is_match(&app.name)))
        .collect();
    if json {
        let rows: Vec<Row> = apps
            .iter()
            .map(|app| Row {
                name: app.name.clone(),
                version: app.version().to_owned(),
                source: app.source().to_owned(),
                updated: app.installed_at().map(|t| t.to_string()),
                held: app.info.hold,
                dependency: app.info.dependency,
            })
            .collect();
        return super::print_json(&rows);
    }
    let rows: Vec<Vec<String>> = apps
        .iter()
        .map(|app| {
            let updated = app.installed_at().map_or_default(super::format_time);
            let mut info = Vec::new();
            if app.info.hold {
                info.push("Held");
            }
            if app.info.dependency {
                info.push("Dependency");
            }
            vec![
                app.name.clone(),
                app.version().to_owned(),
                app.source().to_owned(),
                updated,
                info.join(", "),
            ]
        })
        .collect();
    super::table(&["Name", "Version", "Source", "Updated", "Info"], &rows);
    Ok(())
}

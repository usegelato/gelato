use anyhow::Result;

use crate::ctx::Ctx;
use crate::installed::Installed;

pub fn run(ctx: &Ctx, query: Option<&str>) -> Result<()> {
    let pattern = query
        .map(|q| regex::RegexBuilder::new(q).case_insensitive(true).build())
        .transpose()?;
    let rows: Vec<Vec<String>> = Installed::all(&ctx.layout)?
        .into_iter()
        .filter(|app| pattern.as_ref().is_none_or(|p| p.is_match(&app.name)))
        .map(|app| {
            let updated = app.installed_at().map_or_default(super::format_time);
            let mut info = Vec::new();
            if app.info.hold {
                info.push("Held");
            }
            if app.info.dependency {
                info.push("Dependency");
            }
            let info = info.join(", ");
            vec![
                app.name.clone(),
                app.version().to_owned(),
                app.source().to_owned(),
                updated,
                info,
            ]
        })
        .collect();
    super::table(&["Name", "Version", "Source", "Updated", "Info"], &rows);
    Ok(())
}

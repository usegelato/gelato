use anyhow::Result;

use crate::cache::{self, human_size};
use crate::cli::CacheCommand;
use crate::ctx::Ctx;
use crate::output;

pub fn run(ctx: &Ctx, command: Option<CacheCommand>) -> Result<()> {
    let entries = cache::list(&ctx.layout.cache)?;
    let matches = |app: &str, apps: &[String]| {
        apps.is_empty() || apps.iter().any(|a| a == "*" || a.eq_ignore_ascii_case(app))
    };
    match command.unwrap_or(CacheCommand::Show { apps: Vec::new() }) {
        CacheCommand::Show { apps } => {
            let shown: Vec<_> = entries.iter().filter(|e| matches(&e.app, &apps)).collect();
            let rows: Vec<Vec<String>> = shown
                .iter()
                .map(|e| vec![e.app.clone(), e.version.clone(), human_size(e.size)])
                .collect();
            super::table(&["Name", "Version", "Size"], &rows);
            let total: u64 = shown.iter().map(|e| e.size).sum();
            output::info(format!(
                "Total: {} ({})",
                output::count(shown.len(), "file"),
                human_size(total)
            ));
        }
        CacheCommand::Rm { apps } => {
            let _lock = ctx.layout.lock()?;
            let mut freed = 0;
            let mut removed = 0;
            for entry in entries.iter().filter(|e| matches(&e.app, &apps)) {
                std::fs::remove_file(&entry.path)?;
                freed += entry.size;
                removed += 1;
            }
            output::info(format!(
                "Removed {} ({})",
                output::count(removed, "file"),
                human_size(freed)
            ));
        }
    }
    Ok(())
}

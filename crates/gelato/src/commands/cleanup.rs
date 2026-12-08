use std::time::Instant;

use anyhow::{Result, bail};

use crate::cache::{self, human_size};
use crate::ctx::Ctx;
use crate::install;
use crate::output;

/// `cleanup`: removes old versions (also Scoop's), interrupted installs and, with `--cache`,
/// outdated downloads.
pub fn run(ctx: &Ctx, apps: &[String], all: bool, with_cache: bool) -> Result<()> {
    if apps.is_empty() && !all {
        bail!("name the apps to clean up, or use `*` for all");
    }
    let _lock = ctx.layout.lock()?;
    let start = Instant::now();
    let mut failed = 0;
    let mut freed = 0;
    let installed = super::installed_apps(ctx, apps, all)?;
    let cached = if with_cache {
        cache::list(&ctx.layout.cache)?
    } else {
        Vec::new()
    };
    for app in &installed {
        if let Err(err) = install::tidy(&ctx.layout, &app.name) {
            failed += 1;
            output::error(&err.context(format!("couldn't clean up '{}'", app.name)));
        }
        if with_cache {
            // The previous version's downloads stay for `rollback`.
            let previous = app.previous().ok().flatten();
            let mut keep = vec![app.version()];
            keep.extend(previous.as_ref().and_then(|p| p.version()));
            freed += cache::prune_from(&cached, &app.name, &keep)?;
        }
    }
    output::summary(
        format!(
            "Cleaned up {}",
            output::count(installed.len() - failed, "app")
        ),
        start.elapsed(),
    );
    if with_cache {
        output::info(format!("Freed {} of downloads", human_size(freed)));
    }
    if all || apps.iter().any(|a| a == "*") {
        // Dependencies nothing needs anymore, such as one an app's update dropped.
        let mut removed = Vec::new();
        failed += super::install::remove_unneeded(ctx, None, &mut removed);
        if !removed.is_empty() {
            let noun = if removed.len() == 1 {
                "dependency"
            } else {
                "dependencies"
            };
            output::summary(
                format!("Uninstalled {} {noun} nothing needs anymore", removed.len()),
                start.elapsed(),
            );
            for app in &removed {
                output::change(&output::Change::Removed, &app.name, app.version());
            }
        }
    }
    if failed > 0 {
        bail!("{} failed", output::count(failed, "app"));
    }
    Ok(())
}

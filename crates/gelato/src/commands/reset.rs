use anyhow::{Result, bail};

use crate::ctx::Ctx;
use crate::link::App;
use crate::manifest::Arch;
use crate::output::{self, Change};

/// `reset`: recreate an app's shims, shortcuts and environment (also how one of two apps that
/// provide the same command takes it back).
pub fn run(ctx: &Ctx, apps: &[String]) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    let mut failed = 0;
    for app in super::installed_apps(ctx, apps, false)? {
        let arch = app.info.arch().unwrap_or_else(Arch::system);
        let linked = App {
            layout: &ctx.layout,
            name: &app.name,
            manifest: &app.manifest,
            arch,
            dir: &app.dir,
        };
        let result = linked.unlink().and_then(|()| linked.link());
        match result {
            Ok(()) => output::change(&Change::Updated, &app.name, "reset"),
            Err(err) => {
                failed += 1;
                output::error(&err.context(format!("failed to reset '{}'", app.name)));
            }
        }
    }
    if failed > 0 {
        bail!("{} failed", output::count(failed, "app"));
    }
    Ok(())
}

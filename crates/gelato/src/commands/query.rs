//! Small commands that look things up: cat, prefix, which, home, hold/unhold, depends.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use crate::ctx::Ctx;
use crate::installed::Installed;
use crate::link::shim_target;
use crate::lookup;
use crate::output;

pub fn cat(ctx: &Ctx, app: &str) -> Result<()> {
    let found = lookup::find(ctx, app)?;
    anstream::println!("{}", found.json.trim_end());
    Ok(())
}

pub fn prefix(ctx: &Ctx, app: &str) -> Result<()> {
    let installed = Installed::get(&ctx.layout, app)?;
    anstream::println!("{}", installed.dir.display());
    Ok(())
}

pub fn home(ctx: &Ctx, app: &str) -> Result<()> {
    let found = lookup::find(ctx, app)?;
    let homepage = found
        .manifest
        .homepage
        .with_context(|| format!("'{}' has no homepage", found.name))?;
    if !(homepage.starts_with("https://") || homepage.starts_with("http://")) {
        bail!("refusing to open '{homepage}': not a web address");
    }
    std::process::Command::new("explorer.exe")
        .arg(&homepage)
        .spawn()?;
    Ok(())
}

/// `which`: the program a command runs, through its shim if it has one.
pub fn which(ctx: &Ctx, command: &str, json: bool) -> Result<()> {
    let (path, shim) = resolve(ctx, command)?;
    if json {
        #[derive(serde::Serialize)]
        struct Which<'a> {
            command: &'a str,
            path: PathBuf,
            /// The shim that runs it, when gelato (or Scoop) made one.
            shim: Option<PathBuf>,
        }
        return super::print_json(&Which {
            command,
            path,
            shim,
        });
    }
    anstream::println!("{}", path.display());
    Ok(())
}

/// The program `command` runs and the shim it runs through, if any.
fn resolve(ctx: &Ctx, command: &str) -> Result<(PathBuf, Option<PathBuf>)> {
    let base = ctx.layout.shims().join(command.to_lowercase());
    for ext in ["shim", "cmd", "ps1"] {
        let shim = PathBuf::from(format!("{}.{ext}", base.display()));
        if let Some(target) = shim_target(&shim) {
            // The program users call: the .exe beside a .shim file.
            let shim = if ext == "shim" {
                shim.with_extension("exe")
            } else {
                shim
            };
            return Ok((target, Some(shim)));
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let exts = ["", ".exe", ".cmd", ".bat", ".ps1", ".com"];
    let found = std::env::split_paths(&path)
        .flat_map(|dir| exts.iter().map(move |e| dir.join(format!("{command}{e}"))))
        .find(|p| p.is_file())
        .with_context(|| format!("'{command}' not found"))?;
    Ok((found, None))
}

pub fn hold(ctx: &Ctx, apps: &[String], hold: bool) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    for name in apps {
        let mut app = Installed::get(&ctx.layout, name)?;
        app.info.hold = hold;
        app.save_info()?;
        if hold {
            output::info(format!("'{}' is now held at {}", app.name, app.version()));
        } else {
            output::info(format!("'{}' is no longer held", app.name));
        }
    }
    Ok(())
}

/// `depends`: the app's dependencies in install order, each marked if installed.
pub fn depends(ctx: &Ctx, app: &str) -> Result<()> {
    let mut order = Vec::new();
    collect(ctx, app, &mut Vec::new(), &mut order)?;
    let rows: Vec<Vec<String>> = order
        .into_iter()
        .map(|(name, source)| {
            let installed = Installed::read(&ctx.layout, &name).ok().flatten().is_some();
            vec![
                name,
                source,
                if installed {
                    "installed".to_owned()
                } else {
                    String::new()
                },
            ]
        })
        .collect();
    super::table(&["Name", "Source", "Status"], &rows);
    Ok(())
}

fn collect(
    ctx: &Ctx,
    query: &str,
    visiting: &mut Vec<String>,
    order: &mut Vec<(String, String)>,
) -> Result<()> {
    let found = lookup::find(ctx, query)?;
    let key = found.name.to_ascii_lowercase();
    if order.iter().any(|(n, _)| n.eq_ignore_ascii_case(&key)) {
        return Ok(());
    }
    if visiting.contains(&key) {
        bail!("circular dependency on '{}'", found.name);
    }
    visiting.push(key);
    // The same dependencies `install` adds: `depends` plus helper apps (7zip, innounp, ...).
    let preferred = ctx.arch(None)?;
    let arch = found
        .manifest
        .supported_arch(preferred)
        .unwrap_or(preferred);
    for dep in crate::install::dependencies(&ctx.layout, &found.manifest, arch)? {
        collect(ctx, &dep, visiting, order)?;
    }
    visiting.pop();
    let source = found.bucket.or(found.url).unwrap_or_default();
    order.push((found.name, source));
    Ok(())
}

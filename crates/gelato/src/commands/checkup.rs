use anyhow::Result;

use crate::ctx::Ctx;
use crate::env;
use crate::extract::Helper;
use crate::installed::Installed;
use crate::layout::Layout;
use crate::output;

/// `checkup`: problems that make installs fail or apps unreachable.
pub fn run(ctx: &Ctx) -> Result<()> {
    let layout = &ctx.layout;
    let mut problems = 0;
    let mut problem = |message: String| {
        problems += 1;
        output::warn(message);
    };

    let shims = layout.shims();
    if !env::path_contains(&shims.display().to_string())? {
        problem(format!(
            "{} isn't on your PATH; run `gelato setup` to add it",
            Layout::friendly(&shims)
        ));
    }
    if !layout.root.join("buckets").join("main").exists() {
        problem("the main bucket isn't added; run `gelato bucket add main`".to_owned());
    }
    for helper in [Helper::SevenZip, Helper::Innounp, Helper::Dark] {
        if helper.path(layout).is_none() {
            output::detail(format!(
                "helper '{}' isn't installed (installed on demand)",
                helper.app()
            ));
        }
    }
    if !long_paths_enabled() {
        problem(
            "long paths are disabled; some apps need them (see `LongPathsEnabled` in the registry)"
                .to_owned(),
        );
    }
    for leftover in leftovers(layout)? {
        problem(format!(
            "{} is left over from an interrupted install; run `gelato cleanup *`",
            Layout::friendly(&leftover)
        ));
    }
    for app in Installed::all(layout)? {
        for path in crate::link::unlinked_persist(layout, &app) {
            problem(format!(
                "{} is no longer linked to its persisted copy, so changes to it would be lost \
                 with the next update; run `gelato reset {}` to keep the newer one",
                Layout::friendly(&path),
                app.name
            ));
        }
    }

    if crate::schedule::last_run_had_error(layout) {
        problem(format!(
            "the last scheduled update reported errors; see {}",
            Layout::friendly(&crate::schedule::log_path(layout))
        ));
    }

    if problems == 0 {
        output::info("No problems found");
    } else {
        output::info(format!("Found {}", output::count(problems, "problem")));
    }
    Ok(())
}

fn long_paths_enabled() -> bool {
    windows_registry::LOCAL_MACHINE
        .open(r"SYSTEM\CurrentControlSet\Control\FileSystem")
        .and_then(|key| key.get_u32("LongPathsEnabled"))
        .is_ok_and(|v| v == 1)
}

fn leftovers(layout: &Layout) -> Result<Vec<std::path::PathBuf>> {
    let mut found = Vec::new();
    for app in crate::installed::app_dirs(layout)? {
        for name in [crate::layout::STAGING, crate::layout::BACKUP] {
            let path = layout.app(&app).join(name);
            if std::fs::symlink_metadata(&path).is_ok() {
                found.push(path);
            }
        }
    }
    Ok(found)
}

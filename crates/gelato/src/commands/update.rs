use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::bucket::Bucket;
use crate::ctx::Ctx;
use crate::install::{self, Options};
use crate::installed::Installed;
use crate::lookup;
use crate::manifest::Manifest;
use crate::output;
use crate::selfupdate;
use crate::version;

/// Buckets older than this get fetched before `install`, as in Scoop.
const STALE_AFTER: jiff::SignedDuration = jiff::SignedDuration::from_hours(3);

/// `update`: gelato and the buckets without arguments, else the named (or all) apps. A
/// `scheduled` run (the `auto_update` task) always updates gelato and the buckets first.
pub fn run(
    ctx: &Ctx,
    apps: &[String],
    all: bool,
    force: bool,
    scheduled: bool,
    options: Options,
) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    if apps.is_empty() && !all {
        return update_self_and_buckets(ctx, true);
    }
    if scheduled {
        output::set_unattended();
        output::log_to(&crate::schedule::log_path(&ctx.layout));
        update_self_and_buckets(ctx, false)?;
    } else {
        auto_update(ctx, false)?;
    }

    let mut planner = install::Planner::new(ctx, options);
    let mut cache = lookup::Cache::new(ctx);
    // Apps that can't be updated don't stop the others; they fail the command at the end.
    let mut unplanned = 0;
    for app in super::installed_apps(ctx, apps, all)? {
        if app.info.hold {
            output::info(format!(
                "'{}' is held at {}; skipping",
                app.name,
                app.version()
            ));
            continue;
        }
        let found = match cache.for_installed(&app) {
            Ok(found) => found,
            Err(err) => {
                output::warn(format!("can't update '{}': {err:#}", app.name));
                continue;
            }
        };
        if !force && !version::is_newer(&found.manifest.version, app.version()) {
            if !all && !apps.iter().any(|a| a == "*") {
                output::info(format!("'{}' {} is up to date", app.name, app.version()));
            }
            continue;
        }
        let name = app.name.clone();
        if let Err(err) = planner.update(app, found) {
            unplanned += 1;
            output::error(&err.context(format!("can't update '{name}'")));
        }
    }
    let tasks = planner.into_tasks();
    if tasks.is_empty() && unplanned == 0 {
        output::info("Everything is up to date");
        return Ok(());
    }
    let wanted = tasks.len() + unplanned;
    let done = install::run(ctx, tasks, options)?;
    if done < wanted {
        bail!(
            "{} of {} failed",
            wanted - done,
            output::count(wanted, "app")
        );
    }
    Ok(())
}

/// `rollback`: puts back the version each app's last update replaced, from the cache when it
/// is still there, then holds the app so that `update *` doesn't undo it.
pub fn rollback(ctx: &Ctx, apps: &[String]) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    let options = Options {
        use_cache: true,
        check_hash: true,
        independent: false,
        arch: None,
    };
    let mut planner = install::Planner::new(ctx, options);
    let mut targets = Vec::new();
    let mut unplanned = 0;
    for name in apps {
        let result = Installed::get(&ctx.layout, name).and_then(|app| {
            let found = previous_version(ctx, &app)?;
            targets.push((app.name.clone(), found.manifest.version.clone()));
            planner.update(app, found)
        });
        if let Err(err) = result {
            unplanned += 1;
            output::error(&err.context(format!("can't roll back '{name}'")));
        }
    }
    let tasks = planner.into_tasks();
    let wanted = tasks.len() + unplanned;
    let done = install::run(ctx, tasks, options)?;
    for (name, version) in &targets {
        if let Some(mut app) = Installed::read(&ctx.layout, name)?
            && app.version() == version
        {
            app.info.hold = true;
            app.save_info()?;
            output::info(format!(
                "'{name}' is held at {version}; `gelato unhold {name}` lets it update again"
            ));
        }
    }
    if done < wanted {
        bail!(
            "{} of {} failed",
            wanted - done,
            output::count(wanted, "app")
        );
    }
    Ok(())
}

/// The manifest an app had before its last update, as recorded then.
fn previous_version(ctx: &Ctx, app: &Installed) -> Result<lookup::Found> {
    let previous = app.previous()?.with_context(|| {
        format!(
            "'{}' has no earlier version to go back to (gelato records one with each update)",
            app.name
        )
    })?;
    let json = serde_json::to_string_pretty(&previous.manifest)?;
    let manifest = Manifest::from_json(&json).context("invalid recorded manifest")?;
    let trusted = previous
        .install
        .bucket
        .as_deref()
        .and_then(|name| Bucket::find(&ctx.layout, name).ok().flatten())
        .is_some_and(|bucket| ctx.trusts(&bucket));
    Ok(lookup::Found {
        name: app.name.clone(),
        bucket: previous.install.bucket,
        url: previous.install.url,
        manifest,
        json,
        trusted,
    })
}

/// Fetches every bucket in parallel and records the time, like `scoop update`.
pub fn update_buckets(ctx: &Ctx) -> Result<()> {
    let start = Instant::now();
    let buckets = Bucket::all(&ctx.layout)?;
    let results: Vec<(String, Result<bool>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = buckets
            .iter()
            .map(|bucket| {
                let bar = output::spinner(format!("Updating {}", bucket.name));
                scope.spawn(move || {
                    let result = bucket.update();
                    bar.finish_and_clear();
                    (bucket.name.clone(), result)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("bucket update panicked"))
            .collect()
    });

    let mut failed = 0;
    let mut changed = Vec::new();
    for (name, result) in results {
        match result {
            Ok(true) => changed.push(name),
            Ok(false) => {}
            Err(err) => {
                failed += 1;
                output::warn(format!("couldn't update bucket '{name}': {err:#}"));
            }
        }
    }
    output::summary(
        format!(
            "Updated {}",
            output::count(buckets.len() - failed, "bucket")
        ),
        start.elapsed(),
    );
    for name in changed {
        output::change(&output::Change::Updated, &name, "new manifests");
    }
    let mut config = crate::config::Config::load()?;
    config.set(
        "last_update",
        &jiff::ZonedDateTime::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.f%:z")
            .to_string(),
    );
    config.save()
}

/// Runs gelato's self-update check concurrently with fetching all buckets.
pub fn update_self_and_buckets(ctx: &Ctx, warn_on_self_update_error: bool) -> Result<()> {
    let (self_result, buckets_result) = std::thread::scope(|scope| {
        let self_handle = scope.spawn(|| selfupdate::update(ctx));
        let buckets_result = update_buckets(ctx);
        let self_result = self_handle.join().expect("self-update panicked");
        (self_result, buckets_result)
    });
    if let Err(err) = self_result {
        if warn_on_self_update_error {
            output::warn(format!("{err:#}"));
        } else {
            output::detail(format!("couldn't check for a gelato update: {err:#}"));
        }
    }
    buckets_result
}

/// The `auto_refresh` setting: how long after the last update `install` and friends update
/// gelato and the buckets first. Hours (3 when unset, as in Scoop), or `false`/`never` for never.
pub fn refresh_after(value: Option<&serde_json::Value>) -> Result<Option<jiff::SignedDuration>> {
    use serde_json::Value;
    let hours = match value {
        None | Some(Value::Bool(true)) => return Ok(Some(STALE_AFTER)),
        Some(Value::Bool(false)) => return Ok(None),
        Some(Value::String(s))
            if ["never", "off", "false"].contains(&s.to_ascii_lowercase().as_str()) =>
        {
            return Ok(None);
        }
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => return Ok(Some(STALE_AFTER)),
        Some(Value::String(s)) => s.trim().parse::<u32>().ok(),
        Some(Value::Number(n)) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Some(_) => None,
    }
    .context("auto_refresh is a number of hours, or `false` to never refresh by itself")?;
    Ok(Some(jiff::SignedDuration::from_hours(i64::from(hours))))
}

/// Scoop updates itself and its buckets before installing when it last did so over 3 hours ago;
/// the `auto_refresh` setting changes the hours or turns it off.
pub fn auto_update(ctx: &Ctx, skip: bool) -> Result<()> {
    if skip {
        return Ok(());
    }
    let after = match refresh_after(ctx.config.get("auto_refresh")) {
        Ok(Some(after)) => after,
        Ok(None) => return Ok(()),
        Err(err) => {
            output::warn(format!("{err:#}; using {} hours", STALE_AFTER.as_hours()));
            STALE_AFTER
        }
    };
    let last = ctx
        .config
        .get_str("last_update")
        .and_then(|s| s.parse::<jiff::Timestamp>().ok());
    let stale = last.is_none_or(|t| jiff::Timestamp::now().duration_since(t) > after);
    if !stale {
        return Ok(());
    }
    update_self_and_buckets(ctx, false)
}

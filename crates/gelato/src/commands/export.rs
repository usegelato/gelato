//! `export` / `import`: Scoop's scoopfile format, so files move between Scoop and gelato.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::bucket::Bucket;
use crate::config::Config;
use crate::ctx::Ctx;
use crate::install::{self, Options};
use crate::installed::Installed;
use crate::lookup;
use crate::manifest::Arch;
use crate::output;
use crate::schedule::{self, Schedule};

const HELD: &str = "Held package";
const DEPENDENCY: &str = "Dependency";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BucketEntry {
    name: String,
    source: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AppEntry {
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    source: String,
    /// Comma-separated flags: "Held package", "Dependency", or an architecture other than the machine's.
    #[serde(default)]
    info: String,
}

#[derive(Serialize, Deserialize)]
struct Scoopfile {
    #[serde(default)]
    buckets: Vec<BucketEntry>,
    #[serde(default)]
    apps: Vec<AppEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    config: Option<serde_json::Map<String, serde_json::Value>>,
}

pub fn export(ctx: &Ctx, with_config: bool) -> Result<()> {
    let buckets = Bucket::all(&ctx.layout)?
        .into_iter()
        .filter_map(|b| {
            Some(BucketEntry {
                source: b.url()?,
                name: b.name,
            })
        })
        .collect();
    let apps = Installed::all(&ctx.layout)?
        .into_iter()
        .map(|app| {
            let mut info = Vec::new();
            if app.info.hold {
                info.push(HELD.to_owned());
            }
            if app.info.dependency {
                info.push(DEPENDENCY.to_owned());
            }
            if let Some(arch) = app.info.arch().filter(|a| *a != Arch::system()) {
                info.push(arch.as_str().to_owned());
            }
            AppEntry {
                version: app.version().to_owned(),
                source: app.source().to_owned(),
                info: info.join(", "),
                name: app.name,
            }
        })
        .collect();
    let mut config = with_config.then(|| ctx.config.values().clone());
    // Never export credentials.
    if let Some(config) = &mut config {
        config.remove("gh_token");
        config.remove("proxy");
    }
    let file = Scoopfile {
        buckets,
        apps,
        config,
    };
    anstream::println!("{}", serde_json::to_string_pretty(&file)?);
    Ok(())
}

pub fn import(ctx: &Ctx, path: &str) -> Result<()> {
    let text = if path.starts_with("https://") || path.starts_with("http://") {
        ctx.http()?.get_text(path)?
    } else {
        std::fs::read_to_string(path).with_context(|| format!("can't read {path}"))?
    };
    let file: Scoopfile = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("{path} isn't a scoopfile"))?;
    let _lock = ctx.layout.lock()?;

    let mut auto_update = None;
    if let Some(values) = file.config {
        let mut config = Config::load()?;
        for (key, value) in values {
            if key.eq_ignore_ascii_case("auto_update") {
                auto_update = Some(match &value {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                });
            }
            config.set_value(&key, value);
        }
        config.save()?;
    }
    // Reload context so imported `trusted_buckets`, `default_architecture`, etc. take effect now.
    let ctx = Ctx::new()?;
    if let Some(value) = auto_update {
        let schedule = Schedule::parse(&value)?;
        schedule::apply(&ctx, schedule)?;
    }

    import_buckets(&ctx, &file.buckets)?;

    let options = Options {
        use_cache: true,
        check_hash: true,
        independent: false,
        arch: None,
    };
    let mut planner = install::Planner::new(&ctx, options);
    let mut to_hold = Vec::new();
    let mut unplanned = 0usize;
    for app in &file.apps {
        let flags: Vec<&str> = app.info.split(", ").collect();
        let arch = flags.iter().find_map(|f| Arch::parse(f).ok());
        let is_dep = flags.contains(&DEPENDENCY);
        if flags.contains(&HELD) {
            to_hold.push(app.name.clone());
        }
        let query = match app.source.as_str() {
            "" => app.name.clone(),
            s if Bucket::find(&ctx.layout, s)?.is_some() => format!("{s}/{}", app.name),
            s if s.contains("://") || s.to_ascii_lowercase().ends_with(".json") => s.to_owned(),
            _ => app.name.clone(),
        };
        let result = lookup::find(&ctx, &query).and_then(|found| {
            if let Some(mut installed) = Installed::read(&ctx.layout, &found.name)? {
                if installed.info.dependency && !is_dep {
                    installed.info.dependency = false;
                    installed.save_info()?;
                }
                return Ok(());
            }
            planner.install(found, arch, is_dep)
        });
        if let Err(err) = result {
            unplanned += 1;
            output::error(&err.context(format!("couldn't import '{}'", app.name)));
        }
    }

    let tasks = planner.into_tasks();
    let planned_count = tasks.len();
    let done = install::run(&ctx, tasks, options)?;
    for name in &to_hold {
        if let Some(mut installed) = Installed::read(&ctx.layout, name)?
            && !installed.info.hold
        {
            installed.info.hold = true;
            installed.save_info()?;
        }
    }

    let failed = unplanned + (planned_count - done);
    if failed > 0 {
        bail!(
            "{failed} of {} failed",
            output::count(file.apps.len(), "app")
        );
    }
    Ok(())
}

/// Clones any buckets listed in the scoopfile that aren't added yet, in parallel.
fn import_buckets(ctx: &Ctx, buckets: &[BucketEntry]) -> Result<()> {
    let missing: Vec<&BucketEntry> = buckets
        .iter()
        .filter(|b| Bucket::find(&ctx.layout, &b.name).ok().flatten().is_none())
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let layout = &ctx.layout;
    let results: Vec<(&str, Result<Bucket>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = missing
            .iter()
            .map(|bucket| {
                let bar = output::spinner(format!("Cloning {}", bucket.name));
                scope.spawn(move || {
                    let res = Bucket::add(layout, &bucket.name, &bucket.source);
                    bar.finish_and_clear();
                    (bucket.name.as_str(), res)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("bucket clone panicked"))
            .collect()
    });
    for (name, res) in results {
        res.with_context(|| format!("can't add bucket '{name}'"))?;
        output::change(&output::Change::Added, name, "bucket");
    }
    Ok(())
}

//! `export` / `import`: Scoop's scoopfile format, so files move between Scoop and gelato.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::bucket::Bucket;
use crate::config::Config;
use crate::ctx::Ctx;
use crate::install::{self, Options};
use crate::installed::Installed;
use crate::manifest::Arch;
use crate::output;

const HELD: &str = "Held package";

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
    /// Comma-separated flags: "Held package", an architecture other than the machine's.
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

    if let Some(values) = file.config {
        let mut config = Config::load()?;
        for (key, value) in values {
            let value = match value {
                serde_json::Value::String(s) => s,
                other => other.to_string(),
            };
            config.set(&key, &value);
        }
        config.save()?;
    }
    for bucket in &file.buckets {
        if Bucket::find(&ctx.layout, &bucket.name)?.is_none() {
            Bucket::add(&ctx.layout, &bucket.name, &bucket.source)
                .with_context(|| format!("can't add bucket '{}'", bucket.name))?;
            output::change(&output::Change::Added, &bucket.name, "bucket");
        }
    }

    let mut failed = 0;
    for app in &file.apps {
        let flags: Vec<&str> = app.info.split(", ").collect();
        let arch = flags.iter().find_map(|f| Arch::parse(f).ok());
        let query = match app.source.as_str() {
            "" => app.name.clone(),
            s if Bucket::find(&ctx.layout, s)?.is_some() => format!("{s}/{}", app.name),
            s if s.contains("://") || s.to_ascii_lowercase().ends_with(".json") => s.to_owned(),
            _ => app.name.clone(),
        };
        let options = Options {
            use_cache: true,
            check_hash: true,
            independent: false,
            arch,
        };
        let result = install::plan_install(ctx, &[query], options).and_then(|tasks| {
            let wanted = tasks.len();
            if install::run(ctx, tasks, options)? < wanted {
                bail!("install failed");
            }
            if flags.contains(&HELD) {
                let mut installed = Installed::get(&ctx.layout, &app.name)?;
                installed.info.hold = true;
                installed.save_info()?;
            }
            Ok(())
        });
        if let Err(err) = result {
            failed += 1;
            output::error(&err.context(format!("couldn't import '{}'", app.name)));
        }
    }
    if failed > 0 {
        bail!(
            "{} of {} failed",
            failed,
            output::count(file.apps.len(), "app")
        );
    }
    Ok(())
}

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::bucket::Bucket;
use crate::ctx::Ctx;
use crate::known;
use crate::manifest::{List, Pair};
use crate::output;

/// Just what search shows; skips parsing (and validating) whole manifests.
#[derive(Deserialize)]
struct Summary {
    version: String,
    #[serde(default)]
    bin: List<Pair>,
    #[serde(default)]
    architecture: std::collections::BTreeMap<String, ArchBins>,
}

#[derive(Deserialize)]
struct ArchBins {
    #[serde(default)]
    bin: List<Pair>,
}

/// One app found, as `search --json` shows it.
#[derive(Serialize)]
struct Hit {
    name: String,
    /// `None` for apps in buckets that aren't added (only their names are known).
    version: Option<String>,
    bucket: String,
    bucket_added: bool,
    /// The commands that matched, when the app's name didn't.
    binaries: Vec<String>,
}

/// `search [query]`: a case-insensitive regex over app names and command names.
pub fn run(ctx: &Ctx, query: Option<&str>, json: bool) -> Result<()> {
    let pattern = regex::RegexBuilder::new(query.unwrap_or(""))
        .case_insensitive(true)
        .build()?;
    let buckets = Bucket::all(&ctx.layout)?;
    // Buckets are independent: read them in parallel.
    let results: Vec<Result<Vec<Hit>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = buckets
            .iter()
            .map(|bucket| scope.spawn(|| search(bucket, &pattern)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("search panicked"))
            .collect()
    });
    let mut rows = Vec::new();
    for result in results {
        rows.extend(result?);
    }
    if rows.is_empty() && query.is_some() {
        // Like Scoop: look in the known buckets that aren't added before giving up.
        let elsewhere = known::find(ctx, |app| pattern.is_match(app));
        if !elsewhere.is_empty() {
            output::info(format!(
                "No matches in your buckets; found in {}",
                known::hint(&elsewhere)
            ));
            rows = elsewhere
                .into_iter()
                .map(|m| Hit {
                    name: m.app,
                    version: None,
                    bucket: m.bucket,
                    bucket_added: false,
                    binaries: Vec::new(),
                })
                .collect();
        }
    }
    if json {
        return super::print_json(&rows);
    }
    if rows.is_empty() {
        output::info("No matches found");
        return Ok(());
    }
    let cells: Vec<Vec<String>> = rows
        .into_iter()
        .map(|hit| {
            vec![
                hit.name,
                hit.version.unwrap_or_default(),
                hit.bucket,
                hit.binaries.join(" | "),
            ]
        })
        .collect();
    super::table(&["Name", "Version", "Source", "Binaries"], &cells);
    Ok(())
}

fn search(bucket: &Bucket, pattern: &regex::Regex) -> Result<Vec<Hit>> {
    let mut rows = Vec::new();
    for entry in bucket.manifests()? {
        let Ok(summary) =
            serde_json::from_str::<Summary>(entry.json.trim_start_matches('\u{feff}'))
        else {
            continue;
        };
        let bins = summary
            .bin
            .iter()
            .chain(summary.architecture.values().flat_map(|a| a.bin.iter()));
        let mut commands: Vec<String> = bins
            .map(|pair| {
                let (target, alias) = match pair {
                    Pair::One(target) => (target.as_str(), None),
                    Pair::Many(parts) => (parts.first().map_or("", String::as_str), parts.get(1)),
                };
                alias.cloned().unwrap_or_else(|| command_name(target))
            })
            .filter(|c| pattern.is_match(c))
            .collect();
        commands.dedup();
        if pattern.is_match(&entry.name) || !commands.is_empty() {
            let shown = if pattern.is_match(&entry.name) {
                Vec::new()
            } else {
                commands
            };
            rows.push(Hit {
                name: entry.name,
                version: Some(summary.version),
                bucket: bucket.name.clone(),
                bucket_added: true,
                binaries: shown,
            });
        }
    }
    Ok(rows)
}

fn command_name(target: &str) -> String {
    let file = target.rsplit(['/', '\\']).next().unwrap_or(target);
    file.rsplit_once('.')
        .map_or(file, |(stem, _)| stem)
        .to_owned()
}

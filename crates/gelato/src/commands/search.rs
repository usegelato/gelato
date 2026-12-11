use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::bucket::Bucket;
use crate::ctx::Ctx;
use crate::known;
use crate::manifest::{List, Pair};
use crate::output;

/// Just what search shows when inspecting `bin` entries; skips full manifest validation.
#[derive(Deserialize)]
struct Summary {
    version: String,
    #[serde(default)]
    bin: List<Pair>,
    #[serde(default)]
    architecture: std::collections::BTreeMap<String, ArchBins>,
}

/// Even lighter parse when the app name itself already matched `pattern`.
#[derive(Deserialize)]
struct VersionOnly {
    version: String,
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
    let raw = query.unwrap_or("");
    let pattern = regex::RegexBuilder::new(raw)
        .case_insensitive(true)
        .build()?;
    // Anchors/escapes (e.g. `^rg$`) match against command names, not the whole manifest blob.
    let bytes_pattern = (!raw.contains(['^', '$', '\\']))
        .then(|| {
            regex::bytes::RegexBuilder::new(raw)
                .case_insensitive(true)
                .build()
        })
        .transpose()?;
    let buckets = Bucket::all(&ctx.layout)?;
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    // Multi-bucket search already runs buckets in parallel with one `gix::open` each; only fan
    // out inside a bucket when searching a single bucket, avoiding extra pack-index opens.
    let workers_per_bucket = if buckets.len() == 1 {
        cores.clamp(1, 4)
    } else {
        1
    };
    let results: Vec<Result<Vec<Hit>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = buckets
            .iter()
            .map(|bucket| {
                scope.spawn(|| search(bucket, workers_per_bucket, &pattern, bytes_pattern.as_ref()))
            })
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

fn search(
    bucket: &Bucket,
    max_workers: usize,
    pattern: &regex::Regex,
    bytes_pattern: Option<&regex::bytes::Regex>,
) -> Result<Vec<Hit>> {
    let bucket_name = bucket.name.as_str();
    bucket.scan_matching(
        max_workers,
        &|name| pattern.is_match(name),
        &|bytes| bytes_pattern.is_none_or(|p| p.is_match(bytes)),
        &|name, bytes, name_hit| {
            let body = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            if name_hit {
                let parsed = serde_json::from_slice::<VersionOnly>(body).ok()?;
                return Some(Hit {
                    name: name.to_owned(),
                    version: Some(parsed.version),
                    bucket: bucket_name.to_owned(),
                    bucket_added: true,
                    binaries: Vec::new(),
                });
            }
            let summary = serde_json::from_slice::<Summary>(body).ok()?;
            let bins = summary
                .bin
                .iter()
                .chain(summary.architecture.values().flat_map(|a| a.bin.iter()));
            let mut commands: Vec<String> = bins
                .map(|pair| {
                    let (target, alias) = match pair {
                        Pair::One(target) => (target.as_str(), None),
                        Pair::Many(parts) => {
                            (parts.first().map_or("", String::as_str), parts.get(1))
                        }
                    };
                    alias.cloned().unwrap_or_else(|| command_name(target))
                })
                .filter(|c| pattern.is_match(c))
                .collect();
            commands.dedup();
            (!commands.is_empty()).then(|| Hit {
                name: name.to_owned(),
                version: Some(summary.version),
                bucket: bucket_name.to_owned(),
                bucket_added: true,
                binaries: commands,
            })
        },
    )
}

fn command_name(target: &str) -> String {
    let file = target.rsplit(['/', '\\']).next().unwrap_or(target);
    file.rsplit_once('.')
        .map_or(file, |(stem, _)| stem)
        .to_owned()
}

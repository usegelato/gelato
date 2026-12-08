//! Apps in Scoop's known buckets that aren't added here, so `install` and `search` can name the
//! bucket to add instead of only saying "not found". Each bucket's list of manifests comes from
//! GitHub's API (one request per bucket) and is cached for a day in the download cache.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::bucket::{Bucket, KNOWN};
use crate::ctx::Ctx;
use crate::output;

/// The cache file, named so neither gelato nor Scoop takes it for a download.
const INDEX_FILE: &str = "gelato-known-buckets.json";
/// How long a bucket's list of apps is used before it is fetched again.
const FRESH_FOR: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

/// GitHub's API; tests point `GELATO_TEST_GITHUB_API` at their local server.
#[must_use]
pub fn github_api() -> String {
    std::env::var("GELATO_TEST_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".to_owned())
}

/// `owner/repo` of a `https://github.com/owner/repo` URL.
#[must_use]
pub fn github_repo(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://github.com/")?
        .trim_end_matches('/')
        .trim_end_matches(".git");
    (rest.split('/').count() == 2).then_some(rest)
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    buckets: BTreeMap<String, Listing>,
}

#[derive(Serialize, Deserialize)]
struct Listing {
    /// When it was fetched, in seconds since 1970.
    fetched: i64,
    apps: Vec<String>,
}

/// One app found in a known bucket that isn't added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub bucket: String,
    pub app: String,
}

/// The apps in known buckets not added here whose names satisfy `wanted`, in Scoop's bucket
/// order. Buckets whose list can't be fetched (offline, rate limited) are left out.
pub fn find(ctx: &Ctx, wanted: impl Fn(&str) -> bool) -> Vec<Match> {
    let missing: Vec<&str> = KNOWN
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| Bucket::find(&ctx.layout, name).ok().flatten().is_none())
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let index = listings(ctx, &missing);
    missing
        .iter()
        .filter_map(|bucket| Some((*bucket, index.buckets.get(*bucket)?)))
        .flat_map(|(bucket, listing)| {
            listing
                .apps
                .iter()
                .filter(|app| wanted(app))
                .map(move |app| Match {
                    bucket: bucket.to_owned(),
                    app: app.clone(),
                })
        })
        .collect()
}

/// The cached index, with the lists of `buckets` that are missing or stale fetched again.
fn listings(ctx: &Ctx, buckets: &[&str]) -> Index {
    let path = ctx.layout.cache.join(INDEX_FILE);
    let mut index: Index = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let now = jiff::Timestamp::now();
    let stale: Vec<&str> = buckets
        .iter()
        .copied()
        .filter(|name| {
            index
                .buckets
                .get(*name)
                .is_none_or(|l| now.as_second() - l.fetched > FRESH_FOR.as_secs())
        })
        .collect();
    if stale.is_empty() {
        return index;
    }
    let Ok(http) = ctx.http() else {
        return index;
    };
    let spinner = output::spinner("Looking in Scoop's known buckets");
    let fetched: Vec<(&str, Result<Vec<String>>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = stale
            .iter()
            .map(|name| scope.spawn(move || (*name, fetch(http, name))))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("bucket listing panicked"))
            .collect()
    });
    spinner.finish_and_clear();
    let mut changed = false;
    for (name, result) in fetched {
        match result {
            Ok(apps) => {
                index.buckets.insert(
                    name.to_owned(),
                    Listing {
                        fetched: now.as_second(),
                        apps,
                    },
                );
                changed = true;
            }
            Err(err) => output::detail(format!("can't list bucket '{name}': {err:#}")),
        }
    }
    if changed {
        let saved = std::fs::create_dir_all(&ctx.layout.cache)
            .map_err(anyhow::Error::from)
            .and_then(|()| Ok(std::fs::write(&path, serde_json::to_vec(&index)?)?));
        if let Err(err) = saved {
            output::detail(format!("can't save {}: {err:#}", path.display()));
        }
    }
    index
}

/// The app names in a known bucket, from the file list of its repository's default branch.
fn fetch(http: &crate::http::Http, bucket: &str) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Tree {
        tree: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        path: String,
        #[serde(rename = "type")]
        kind: String,
    }
    let url = crate::bucket::known_url(bucket).context("not a known bucket")?;
    let repo = github_repo(url).context("not a GitHub repository")?;
    let tree: Tree = http.get_json(&format!(
        "{}/repos/{repo}/git/trees/HEAD?recursive=1",
        github_api()
    ))?;
    let names = |folder: &str| -> Vec<String> {
        tree.tree
            .iter()
            .filter(|item| item.kind == "blob")
            .filter_map(|item| item.path.strip_prefix(folder)?.strip_suffix(".json"))
            .filter(|name| !name.contains('/'))
            .map(str::to_owned)
            .collect()
    };
    // Manifests live in `bucket/`, or at the top in older buckets.
    let apps = names("bucket/");
    Ok(if apps.is_empty() { names("") } else { apps })
}

/// `the extras bucket: add it with ...` or `the extras and versions buckets: add one with ...`.
#[must_use]
pub fn hint(matches: &[Match]) -> String {
    let mut buckets: Vec<&str> = matches.iter().map(|m| m.bucket.as_str()).collect();
    buckets.dedup();
    match buckets.as_slice() {
        [one] => format!("the {one} bucket: add it with `gelato bucket add {one}`"),
        [rest @ .., last] => format!(
            "the {} and {last} buckets: add one with `gelato bucket add {}`",
            rest.join(", "),
            buckets[0]
        ),
        [] => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_github_repositories() {
        assert_eq!(
            github_repo("https://github.com/ScoopInstaller/Main"),
            Some("ScoopInstaller/Main")
        );
        assert_eq!(github_repo("https://github.com/a/b.git/"), Some("a/b"));
        assert_eq!(github_repo("https://gitlab.com/a/b"), None);
        assert_eq!(github_repo("https://github.com/a"), None);
    }

    #[test]
    fn hints_name_the_buckets() {
        let m = |bucket: &str| Match {
            bucket: bucket.to_owned(),
            app: "x".to_owned(),
        };
        assert_eq!(
            hint(&[m("extras")]),
            "the extras bucket: add it with `gelato bucket add extras`"
        );
        assert_eq!(
            hint(&[m("extras"), m("versions"), m("games")]),
            "the extras, versions and games buckets: add one with `gelato bucket add extras`"
        );
        assert_eq!(hint(&[]), "");
    }
}

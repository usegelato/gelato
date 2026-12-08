//! Explains a download that doesn't match the hash in its manifest. Usually either the bucket
//! has fixed the manifest since it was last fetched (fetching it again helps), or the file was
//! replaced upstream after the manifest was written (the bucket's maintainers need to know).

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::bucket::Bucket;
use crate::ctx::Ctx;
use crate::known::{github_api, github_repo};
use crate::lookup::Found;
use crate::manifest::Manifest;
use crate::output;

/// What to do about `found`'s download not matching its hash. Fetches the app's bucket to see
/// whether it has a fix.
pub fn explain(ctx: &Ctx, found: &Found) -> String {
    let Some(name) = found.bucket.as_deref() else {
        let source = found.url.as_deref().unwrap_or("its manifest");
        return format!(
            "the file was probably replaced after {source} was written; tell whoever publishes it"
        );
    };
    let Some(bucket) = Bucket::find(&ctx.layout, name).ok().flatten() else {
        return format!("bucket '{name}' isn't added anymore");
    };
    let spinner = output::spinner(format!("Checking bucket {name} for a fix"));
    let updated = bucket.update();
    spinner.finish_and_clear();
    if let Err(err) = updated {
        return format!("couldn't check bucket '{name}' for a fix: {err:#}");
    }
    let entry = match bucket.manifest(&found.name) {
        Ok(Some(entry)) => entry,
        Ok(None) => return format!("bucket '{name}' no longer has '{}'", found.name),
        Err(err) => return format!("can't read bucket '{name}': {err:#}"),
    };
    if entry.json != found.json {
        return match Manifest::from_json(&entry.json) {
            Ok(m) if m.version != found.manifest.version => format!(
                "bucket '{name}' was out of date and has '{}' {} now: run the command again",
                found.name, m.version
            ),
            _ => format!(
                "bucket '{name}' was out of date and has a fixed manifest now: run the command \
                 again"
            ),
        };
    }
    let repo = bucket
        .url()
        .as_deref()
        .and_then(github_repo)
        .map(str::to_owned);
    let changed = repo
        .as_deref()
        .and_then(|repo| last_change(ctx, repo, &bucket.manifest_path(&entry.name)).ok())
        .map_or_default(|time| format!(", last changed {}", output::ago(time)));
    let report = repo.map_or_else(
        || format!("tell the maintainers of bucket '{name}'"),
        |repo| format!("report it at https://github.com/{repo}/issues"),
    );
    format!(
        "bucket '{name}' is up to date and its manifest for '{}' still lists this hash{changed}, \
         so the file was probably replaced after the manifest was written: {report}",
        found.name
    )
}

/// When the file at `path` in a GitHub repository last changed, from its latest commit.
fn last_change(ctx: &Ctx, repo: &str, path: &str) -> Result<jiff::Timestamp> {
    let url = format!(
        "{}/repos/{repo}/commits?path={path}&per_page=1",
        github_api()
    );
    commit_time(&ctx.http()?.get_text(&url)?)
}

/// The committer date of the first commit in a GitHub commits API answer.
fn commit_time(json: &str) -> Result<jiff::Timestamp> {
    #[derive(Deserialize)]
    struct Item {
        commit: Commit,
    }
    #[derive(Deserialize)]
    struct Commit {
        committer: Person,
    }
    #[derive(Deserialize)]
    struct Person {
        date: String,
    }
    let items: Vec<Item> = serde_json::from_str(json)?;
    let item = items.first().context("no commits")?;
    Ok(item.commit.committer.date.parse()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_latest_commit_time() {
        let json =
            r#"[{"sha":"abc","commit":{"committer":{"name":"x","date":"2026-12-01T10:00:00Z"}}}]"#;
        assert_eq!(
            commit_time(json).unwrap(),
            "2026-12-01T10:00:00Z".parse::<jiff::Timestamp>().unwrap()
        );
        assert!(commit_time("[]").is_err());
        assert!(commit_time("{}").is_err());
    }
}

//! Finds the manifest for what the user typed: `app`, `bucket/app`, a manifest URL or a path.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::bucket::{Bucket, OpenBucket};
use crate::ctx::Ctx;
use crate::installed::Installed;
use crate::manifest::{Manifest, validate_name};

#[derive(Debug, Clone)]
pub struct Found {
    pub name: String,
    pub bucket: Option<String>,
    /// Manifest URL or path, when not from a bucket.
    pub url: Option<String>,
    pub manifest: Manifest,
    /// The manifest text, stored with the installed app.
    pub json: String,
    /// From one of Scoop's known buckets or one in the `trusted_buckets` config: its scripts
    /// run without asking.
    pub trusted: bool,
}

/// What the user typed, parsed.
#[derive(Debug, PartialEq, Eq)]
pub enum Query<'a> {
    Url(&'a str),
    Path(&'a Path),
    App {
        bucket: Option<&'a str>,
        name: &'a str,
        version: Option<&'a str>,
    },
}

impl<'a> Query<'a> {
    pub fn parse(input: &'a str) -> Result<Self> {
        if input.starts_with("https://") || input.starts_with("http://") {
            return Ok(Self::Url(input));
        }
        let path = Path::new(input);
        if input.to_ascii_lowercase().ends_with(".json") || path.is_file() {
            return Ok(Self::Path(path));
        }
        let (rest, version) = match input.split_once('@') {
            Some((rest, version)) => (rest, Some(version)),
            None => (input, None),
        };
        let (bucket, name) = match rest.split_once('/') {
            Some((bucket, name)) => (Some(bucket), name),
            None => (None, rest),
        };
        validate_name(name)?;
        if let Some(bucket) = bucket {
            validate_name(bucket)?;
        }
        Ok(Self::App {
            bucket,
            name,
            version,
        })
    }

    /// The app name the query refers to.
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Self::Url(url) => file_stem(url),
            Self::Path(path) => file_stem(&path.to_string_lossy()),
            Self::App { name, .. } => (*name).to_owned(),
        }
    }
}

/// Looks up a manifest. Without a bucket, an installed app's own bucket wins, then the first
/// bucket that has it (in Scoop's order).
pub fn find(ctx: &Ctx, input: &str) -> Result<Found> {
    let layout = &ctx.layout;
    match Query::parse(input)? {
        Query::Url(url) => {
            let json = ctx.http()?.get_text(url)?;
            from_source(&file_stem(url), None, Some(url.to_owned()), json)
        }
        Query::Path(path) => {
            let json = std::fs::read_to_string(path)
                .with_context(|| format!("can't read {}", path.display()))?;
            let full = std::path::absolute(path)?.display().to_string();
            from_source(&file_stem(&full), None, Some(full.clone()), json)
        }
        Query::App {
            version: Some(_), ..
        } => {
            bail!("installing a specific version (app@version) isn't supported yet")
        }
        Query::App {
            bucket: Some(bucket),
            name,
            ..
        } => {
            let found = Bucket::find(layout, bucket)?.with_context(|| {
                format!("bucket '{bucket}' isn't added; add it with `gelato bucket add {bucket}`")
            })?;
            from_bucket(ctx, &found, name)?
                .with_context(|| format!("couldn't find '{name}' in bucket '{bucket}'"))
        }
        Query::App {
            bucket: None, name, ..
        } => {
            if let Some(installed) = Installed::read(layout, name)? {
                return for_installed(ctx, &installed);
            }
            find_in_buckets(ctx, name)
        }
    }
}

/// Caches opened buckets across repeated lookups (`status`, `update --all`), so each bucket's
/// git repository and manifest tree are opened once instead of once per installed app.
pub struct Cache<'a> {
    ctx: &'a Ctx,
    buckets: HashMap<String, Option<OpenBucket>>,
}

impl<'a> Cache<'a> {
    #[must_use]
    pub fn new(ctx: &'a Ctx) -> Self {
        Self {
            ctx,
            buckets: HashMap::new(),
        }
    }

    fn bucket(&mut self, name: &str) -> Result<Option<&OpenBucket>> {
        let key = name.to_ascii_lowercase();
        if !self.buckets.contains_key(&key) {
            let opened = Bucket::find(&self.ctx.layout, name)?
                .map(|b| b.open())
                .transpose()?;
            self.buckets.insert(key.clone(), opened);
        }
        Ok(self.buckets.get(&key).and_then(Option::as_ref))
    }

    /// The latest manifest for an installed app, reusing opened buckets.
    pub fn for_installed(&mut self, app: &Installed) -> Result<Found> {
        let Some(bucket_name) = app.info.bucket.as_deref() else {
            return for_installed(self.ctx, app);
        };
        let (open_name, open_is_known, entry) = {
            let open = self.bucket(bucket_name)?.with_context(|| {
                format!(
                    "'{}' came from bucket '{bucket_name}', which isn't added anymore",
                    app.name
                )
            })?;
            let entry = open
                .manifest(&app.name)?
                .with_context(|| format!("bucket '{bucket_name}' no longer has '{}'", app.name))?;
            (open.name.clone(), open.is_known, entry)
        };
        let manifest = Manifest::from_json(&entry.json)
            .with_context(|| format!("invalid manifest '{open_name}/{}'", entry.name))?;
        let trusted = open_is_known
            || self
                .ctx
                .config
                .get_list("trusted_buckets")
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&open_name));
        Ok(Found {
            name: entry.name,
            bucket: Some(open_name),
            url: None,
            manifest,
            json: entry.json,
            trusted,
        })
    }

    /// The latest version of an installed app, skipping full manifest parsing. The manifest text
    /// is kept so release notes can be read only when needed.
    pub fn latest(&mut self, app: &Installed) -> Result<Latest> {
        #[derive(Deserialize)]
        struct VersionOnly {
            version: String,
        }
        let Some(bucket_name) = app.info.bucket.as_deref() else {
            let Found { manifest, json, .. } = for_installed(self.ctx, app)?;
            return Ok(Latest {
                version: manifest.version,
                json,
            });
        };
        let open = self.bucket(bucket_name)?.with_context(|| {
            format!(
                "'{}' came from bucket '{bucket_name}', which isn't added anymore",
                app.name
            )
        })?;
        let entry = open
            .manifest(&app.name)?
            .with_context(|| format!("bucket '{bucket_name}' no longer has '{}'", app.name))?;
        let parsed: VersionOnly =
            serde_json::from_str(entry.json.trim_start_matches('\u{feff}'))
                .with_context(|| format!("invalid manifest '{}/{}'", open.name, entry.name))?;
        Ok(Latest {
            version: parsed.version,
            json: entry.json,
        })
    }
}

/// What [`Cache::latest`] finds.
pub struct Latest {
    pub version: String,
    json: String,
}

impl Latest {
    /// Where to read what changed in the latest version, parsing the manifest when called.
    #[must_use]
    pub fn release_notes(&self) -> Option<String> {
        crate::manifest::release_notes(&self.json)
    }
}

/// The latest manifest for an installed app, from where it was installed.
pub fn for_installed(ctx: &Ctx, app: &Installed) -> Result<Found> {
    if let Some(bucket) = &app.info.bucket {
        let found = Bucket::find(&ctx.layout, bucket)?.with_context(|| {
            format!(
                "'{}' came from bucket '{bucket}', which isn't added anymore",
                app.name
            )
        })?;
        return from_bucket(ctx, &found, &app.name)?
            .with_context(|| format!("bucket '{bucket}' no longer has '{}'", app.name));
    }
    if let Some(url) = &app.info.url {
        return find(ctx, url);
    }
    // Installed without a source (old Scoop installs default to 'main').
    find_in_buckets(ctx, &app.name)
}

fn find_in_buckets(ctx: &Ctx, name: &str) -> Result<Found> {
    let mut found = Vec::new();
    for bucket in Bucket::all(&ctx.layout)? {
        if let Some(app) = from_bucket(ctx, &bucket, name)? {
            found.push(app);
        }
    }
    let mut found = found.into_iter();
    let Some(first) = found.next() else {
        let elsewhere = crate::known::find(ctx, |app| app.eq_ignore_ascii_case(name));
        if elsewhere.is_empty() {
            bail!("couldn't find manifest for '{name}'");
        }
        bail!(
            "couldn't find '{name}' in your buckets; it's in {}",
            crate::known::hint(&elsewhere)
        );
    };
    let others: Vec<_> = found.filter_map(|f| f.bucket).collect();
    if !others.is_empty() {
        crate::output::warn(format!(
            "'{name}' is also in {}; using '{}/{name}'",
            others.join(", "),
            first.bucket.as_deref().unwrap_or_default()
        ));
    }
    Ok(first)
}

fn from_bucket(ctx: &Ctx, bucket: &Bucket, name: &str) -> Result<Option<Found>> {
    let Some(entry) = bucket.manifest(name)? else {
        return Ok(None);
    };
    let manifest = Manifest::from_json(&entry.json)
        .with_context(|| format!("invalid manifest '{}/{}'", bucket.name, entry.name))?;
    Ok(Some(Found {
        name: entry.name,
        bucket: Some(bucket.name.clone()),
        url: None,
        manifest,
        json: entry.json,
        trusted: ctx.trusts(bucket),
    }))
}

fn from_source(
    name: &str,
    bucket: Option<String>,
    url: Option<String>,
    json: String,
) -> Result<Found> {
    validate_name(name)?;
    let manifest =
        Manifest::from_json(&json).with_context(|| format!("invalid manifest for '{name}'"))?;
    Ok(Found {
        name: name.to_owned(),
        bucket,
        url,
        manifest,
        json,
        trusted: false,
    })
}

fn file_stem(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.strip_suffix(".json").unwrap_or(name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_queries() {
        assert_eq!(
            Query::parse("extras/vscode").unwrap(),
            Query::App {
                bucket: Some("extras"),
                name: "vscode",
                version: None
            }
        );
        assert_eq!(
            Query::parse("git@2.40").unwrap(),
            Query::App {
                bucket: None,
                name: "git",
                version: Some("2.40")
            }
        );
        assert_eq!(Query::parse("https://x/y/app.json").unwrap().name(), "app");
        assert!(matches!(
            Query::parse(r"C:\m\app.json").unwrap(),
            Query::Path(_)
        ));
        assert!(Query::parse("../evil").is_err());
    }
}

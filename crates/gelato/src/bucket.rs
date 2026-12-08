//! Buckets: git repositories (or plain folders) of manifests under `<root>\buckets`.
//!
//! Manifests are read from the fetched commit, not from a working tree: gelato clones buckets
//! bare and shallow, and `update` only fetches. Repositories cloned by Scoop work unchanged
//! (their `origin/HEAD` is read). Folders that aren't repositories are read from disk.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail};
use gix::bstr::ByteSlice;

use crate::layout::Layout;
use crate::manifest::validate_name;

/// Scoop's known buckets (`buckets.json`), in Scoop's lookup order.
pub const KNOWN: &[(&str, &str)] = &[
    ("main", "https://github.com/ScoopInstaller/Main"),
    ("extras", "https://github.com/ScoopInstaller/Extras"),
    ("versions", "https://github.com/ScoopInstaller/Versions"),
    ("nirsoft", "https://github.com/ScoopInstaller/Nirsoft"),
    (
        "sysinternals",
        "https://github.com/ScoopInstaller/Sysinternals",
    ),
    ("php", "https://github.com/ScoopInstaller/PHP"),
    (
        "nerd-fonts",
        "https://github.com/matthewjberger/scoop-nerd-fonts",
    ),
    (
        "nonportable",
        "https://github.com/ScoopInstaller/Nonportable",
    ),
    ("java", "https://github.com/ScoopInstaller/Java"),
    ("games", "https://github.com/ScoopInstaller/Games"),
];

static NEVER_INTERRUPT: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct Bucket {
    pub name: String,
    pub path: PathBuf,
}

/// A manifest file found in a bucket.
#[derive(Debug, Clone)]
pub struct Entry {
    /// App name as spelled by the file (`<name>.json`).
    pub name: String,
    pub json: String,
}

impl Bucket {
    /// All local buckets: known ones first, in Scoop's order, then the rest by name.
    pub fn all(layout: &Layout) -> Result<Vec<Self>> {
        let mut buckets = Vec::new();
        let dir = layout.buckets();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(buckets),
            Err(err) => return Err(err).with_context(|| format!("can't read {}", dir.display())),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // `.name.new` is a clone in progress.
            if entry.file_type()?.is_dir() && !name.starts_with('.') {
                buckets.push(Self {
                    name,
                    path: entry.path(),
                });
            }
        }
        let rank = |name: &str| {
            KNOWN
                .iter()
                .position(|(n, _)| *n == name)
                .unwrap_or(KNOWN.len())
        };
        buckets.sort_by(|a, b| (rank(&a.name), &a.name).cmp(&(rank(&b.name), &b.name)));
        Ok(buckets)
    }

    pub fn find(layout: &Layout, name: &str) -> Result<Option<Self>> {
        validate_name(name)?;
        let path = layout.buckets().join(name);
        Ok(path.is_dir().then(|| Self {
            name: name.to_owned(),
            path,
        }))
    }

    /// Clones a bucket (bare and shallow: gelato only ever reads the latest commit).
    pub fn add(layout: &Layout, name: &str, url: &str) -> Result<Self> {
        validate_name(name)?;
        let path = layout.buckets().join(name);
        if path.exists() {
            bail!("bucket '{name}' already exists");
        }
        let staging = layout.buckets().join(format!(".{name}.new"));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging)?;
        let result = (|| -> Result<()> {
            gix::prepare_clone_bare(url, &staging)?
                .with_shallow(gix::remote::fetch::Shallow::DepthAtRemote(NonZeroU32::MIN))
                .fetch_only(gix::progress::Discard, &NEVER_INTERRUPT)?;
            export_scripts(&gix::open(&staging)?)
        })();
        if let Err(err) = result {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err).with_context(|| format!("can't clone {url}"));
        }
        std::fs::rename(&staging, &path)?;
        Ok(Self {
            name: name.to_owned(),
            path,
        })
    }

    pub fn remove(self) -> Result<()> {
        std::fs::remove_dir_all(&self.path)
            .with_context(|| format!("can't remove {}", self.path.display()))
    }

    /// Fetches the bucket's remote. Returns whether new commits arrived; plain folders never change.
    pub fn update(&self) -> Result<bool> {
        let Ok(repo) = gix::open(&self.path) else {
            return Ok(false);
        };
        let before = read_commit(&repo).ok();
        let mut remote = repo
            .find_default_remote(gix::remote::Direction::Fetch)
            .context("bucket has no remote")??;
        // gelato's bare clones configure no refspec: fetch the remote's default branch to
        // where `read_commit` looks first. Scoop's clones keep their own refspecs.
        if remote.refspecs(gix::remote::Direction::Fetch).is_empty() {
            remote = remote.with_refspecs(
                Some("+HEAD:refs/remotes/origin/HEAD"),
                gix::remote::Direction::Fetch,
            )?;
        }
        let mut fetch = remote
            .connect(gix::remote::Direction::Fetch)?
            .prepare_fetch(
                gix::progress::Discard,
                gix::remote::ref_map::Options::default(),
            )?;
        // Keep shallow clones shallow instead of downloading the whole history.
        if repo.is_shallow()? {
            fetch = fetch.with_shallow(gix::remote::fetch::Shallow::DepthAtRemote(NonZeroU32::MIN));
        }
        fetch.receive(gix::progress::Discard, &NEVER_INTERRUPT)?;
        let changed = read_commit(&repo).ok() != before;
        if changed || !self.path.join("scripts").exists() {
            export_scripts(&repo)?;
        }
        Ok(changed)
    }

    /// The remote URL, for git buckets.
    #[must_use]
    pub fn url(&self) -> Option<String> {
        repo_url(&gix::open(&self.path).ok()?)
    }

    /// Whether this is one of Scoop's known buckets, judged by its remote URL, not its name.
    #[must_use]
    pub fn is_known(&self) -> bool {
        self.url().is_some_and(|url| {
            let url = normalize_url(&url);
            KNOWN.iter().any(|(_, known)| normalize_url(known) == url)
        })
    }

    /// Reads one manifest; the app name matches case-insensitively.
    pub fn manifest(&self, app: &str) -> Result<Option<Entry>> {
        let file = format!("{app}.json");
        if let Ok(repo) = gix::open(&self.path) {
            let tree = manifest_tree(&repo)?;
            manifest_from_tree(&repo, &tree, &file)
        } else {
            manifest_from_dir(&manifest_dir(&self.path), &file)
        }
    }

    /// Where an app's manifest lives in the repository: `bucket/<app>.json` or `<app>.json`.
    #[must_use]
    pub fn manifest_path(&self, app: &str) -> String {
        let nested = gix::open(&self.path).is_ok_and(|repo| {
            read_commit(&repo)
                .and_then(|id| Ok(repo.find_commit(id)?.tree()?))
                .is_ok_and(|root| {
                    root.find_entry("bucket")
                        .is_some_and(|e| e.mode().is_tree())
                })
        });
        if nested {
            format!("bucket/{app}.json")
        } else {
            format!("{app}.json")
        }
    }

    /// Counts manifests without reading or decompressing any blob objects.
    pub fn manifest_count(&self) -> Result<usize> {
        if let Ok(repo) = gix::open(&self.path) {
            Ok(count_in_tree(&manifest_tree(&repo)?))
        } else {
            count_in_dir(&manifest_dir(&self.path))
        }
    }

    /// Remote URL, latest commit timestamp and manifest count, opening the repository once.
    pub fn summary(&self) -> Result<(Option<String>, Option<jiff::Timestamp>, usize)> {
        if let Ok(repo) = gix::open(&self.path) {
            let url = repo_url(&repo);
            let updated = repo_updated(&repo);
            let count = manifest_tree(&repo).map_or(0, |t| count_in_tree(&t));
            Ok((url, updated, count))
        } else {
            Ok((None, None, count_in_dir(&manifest_dir(&self.path))?))
        }
    }

    /// Reads all manifests.
    pub fn manifests(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        match gix::open(&self.path) {
            Ok(repo) => {
                let tree = manifest_tree(&repo)?;
                for entry in tree.iter() {
                    let entry = entry?;
                    let file = entry.filename().to_str_lossy();
                    let Some(name) = file.strip_suffix(".json") else {
                        continue;
                    };
                    if !entry.mode().is_blob() {
                        continue;
                    }
                    let blob = repo.find_object(entry.oid())?;
                    entries.push(Entry {
                        name: name.to_owned(),
                        json: blob_text(&blob.data)?,
                    });
                }
            }
            Err(_) => {
                for entry in std::fs::read_dir(manifest_dir(&self.path))? {
                    let path = entry?.path();
                    if path.extension().is_some_and(|e| e == "json") {
                        let name = path
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        entries.push(Entry {
                            name,
                            json: std::fs::read_to_string(&path)?,
                        });
                    }
                }
            }
        }
        Ok(entries)
    }

    /// Opens the bucket once for repeated manifest lookups (e.g. `status`, `update --all`).
    pub fn open(&self) -> Result<OpenBucket> {
        OpenBucket::open(self)
    }
}

/// A bucket opened once, with its manifest index in memory for O(1) lookups.
pub struct OpenBucket {
    pub name: String,
    pub is_known: bool,
    source: OpenSource,
}

enum OpenSource {
    Git {
        repo: Box<gix::Repository>,
        /// Lowercase app name -> (exact app name, blob oid).
        index: std::collections::HashMap<String, (String, gix::ObjectId)>,
    },
    Dir(PathBuf),
}

impl OpenBucket {
    fn open(bucket: &Bucket) -> Result<Self> {
        if let Ok(repo) = gix::open(&bucket.path) {
            let is_known = repo_url(&repo).is_some_and(|url| {
                let url = normalize_url(&url);
                KNOWN.iter().any(|(_, known)| normalize_url(known) == url)
            });
            let mut index = std::collections::HashMap::new();
            {
                let tree = manifest_tree(&repo)?;
                for entry in tree.iter() {
                    let entry = entry?;
                    if !entry.mode().is_blob() {
                        continue;
                    }
                    let file = entry.filename().to_str_lossy();
                    let Some(name) = file.strip_suffix(".json") else {
                        continue;
                    };
                    index.insert(
                        name.to_ascii_lowercase(),
                        (name.to_owned(), entry.oid().to_owned()),
                    );
                }
            }
            Ok(Self {
                name: bucket.name.clone(),
                is_known,
                source: OpenSource::Git {
                    repo: Box::new(repo),
                    index,
                },
            })
        } else {
            Ok(Self {
                name: bucket.name.clone(),
                is_known: false,
                source: OpenSource::Dir(manifest_dir(&bucket.path)),
            })
        }
    }

    /// Reads one manifest; the app name matches case-insensitively.
    pub fn manifest(&self, app: &str) -> Result<Option<Entry>> {
        match &self.source {
            OpenSource::Git { repo, index } => {
                let Some((name, id)) = index.get(&app.to_ascii_lowercase()) else {
                    return Ok(None);
                };
                let blob = repo.find_object(*id)?;
                Ok(Some(Entry {
                    name: name.clone(),
                    json: blob_text(&blob.data)?,
                }))
            }
            OpenSource::Dir(dir) => manifest_from_dir(dir, &format!("{app}.json")),
        }
    }
}

fn manifest_from_tree(
    repo: &gix::Repository,
    tree: &gix::Tree<'_>,
    file: &str,
) -> Result<Option<Entry>> {
    // Fast path: exact case match via git tree binary search.
    let found = if let Some(entry) = tree.find_entry(file)
        && entry.mode().is_blob()
    {
        let name = entry.filename().to_str_lossy();
        Some((name.trim_end_matches(".json").to_owned(), entry.object_id()))
    } else {
        tree.iter().filter_map(Result::ok).find_map(|e| {
            let name = e.filename().to_str_lossy();
            (e.mode().is_blob() && name.eq_ignore_ascii_case(file)).then(|| {
                (
                    name.trim_end_matches(".json").to_owned(),
                    e.oid().to_owned(),
                )
            })
        })
    };
    let Some((name, id)) = found else {
        return Ok(None);
    };
    let blob = repo.find_object(id)?;
    Ok(Some(Entry {
        name,
        json: blob_text(&blob.data)?,
    }))
}

fn manifest_from_dir(dir: &Path, file: &str) -> Result<Option<Entry>> {
    let Some(path) = find_file_ignore_case(dir, file)? else {
        return Ok(None);
    };
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    Ok(Some(Entry {
        name,
        json: std::fs::read_to_string(&path)?,
    }))
}

fn count_in_tree(tree: &gix::Tree<'_>) -> usize {
    tree.iter()
        .filter_map(Result::ok)
        .filter(|e| e.mode().is_blob() && e.filename().ends_with(b".json"))
        .count()
}

fn count_in_dir(dir: &Path) -> Result<usize> {
    let mut count = 0;
    for entry in std::fs::read_dir(dir)? {
        if entry?.path().extension().is_some_and(|e| e == "json") {
            count += 1;
        }
    }
    Ok(count)
}

fn repo_url(repo: &gix::Repository) -> Option<String> {
    let remote = repo
        .find_default_remote(gix::remote::Direction::Fetch)?
        .ok()?;
    Some(
        remote
            .url(gix::remote::Direction::Fetch)?
            .to_bstring()
            .to_string(),
    )
}

fn repo_updated(repo: &gix::Repository) -> Option<jiff::Timestamp> {
    let commit = repo.find_commit(read_commit(repo).ok()?).ok()?;
    jiff::Timestamp::from_second(commit.time().ok()?.seconds).ok()
}

/// The commit to read: `origin/HEAD` in Scoop's clones, `HEAD` in gelato's bare clones.
fn read_commit(repo: &gix::Repository) -> Result<gix::ObjectId> {
    if let Ok(mut origin) = repo.find_reference("refs/remotes/origin/HEAD")
        && let Ok(id) = origin.peel_to_id()
    {
        return Ok(id.detach());
    }
    Ok(repo.head_id().context("bucket has no commits")?.detach())
}

/// Writes the commit's `scripts/` folder to `<bucket>\scripts` in a bare clone, because
/// manifests read helper files from `$bucketsdir\<bucket>\scripts\...`. Scoop's clones have
/// a working tree of their own and are left alone.
fn export_scripts(repo: &gix::Repository) -> Result<()> {
    if !repo.is_bare() {
        return Ok(());
    }
    let dir = repo.git_dir().join("scripts");
    let staging = repo.git_dir().join(".scripts.new");
    let _ = std::fs::remove_dir_all(&staging);
    let root = repo.find_commit(read_commit(repo)?)?.tree()?;
    if let Some(entry) = root.find_entry("scripts")
        && entry.mode().is_tree()
    {
        std::fs::create_dir_all(&staging)?;
        export_tree(repo, &repo.find_tree(entry.object_id())?, &staging)?;
    }
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    if staging.exists() {
        std::fs::rename(&staging, &dir)?;
    }
    Ok(())
}

fn export_tree(repo: &gix::Repository, tree: &gix::Tree<'_>, dir: &Path) -> Result<()> {
    for entry in tree.iter() {
        let entry = entry?;
        let path = crate::extract::safe_join(dir, &entry.filename().to_str_lossy())?;
        if entry.mode().is_tree() {
            std::fs::create_dir_all(&path)?;
            export_tree(repo, &repo.find_tree(entry.oid())?, &path)?;
        } else if entry.mode().is_blob() {
            std::fs::write(&path, &repo.find_object(entry.oid())?.data)?;
        }
    }
    Ok(())
}

/// The tree holding the manifests: `bucket/` if it exists, else the root.
fn manifest_tree(repo: &gix::Repository) -> Result<gix::Tree<'_>> {
    let root = repo.find_commit(read_commit(repo)?)?.tree()?;
    if let Some(entry) = root.find_entry("bucket")
        && entry.mode().is_tree()
    {
        return Ok(repo.find_tree(entry.object_id())?);
    }
    Ok(root)
}

fn manifest_dir(bucket: &Path) -> PathBuf {
    let nested = bucket.join("bucket");
    if nested.is_dir() {
        nested
    } else {
        bucket.to_path_buf()
    }
}

fn find_file_ignore_case(dir: &Path, file: &str) -> Result<Option<PathBuf>> {
    let exact = dir.join(file);
    if exact.is_file() {
        return Ok(Some(exact));
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(None);
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(file)
        {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

fn blob_text(data: &[u8]) -> Result<String> {
    String::from_utf8(data.to_vec()).context("manifest is not UTF-8")
}

fn normalize_url(url: &str) -> String {
    url.trim_end_matches('/')
        .trim_end_matches(".git")
        .to_ascii_lowercase()
}

/// The repository URL of a known bucket.
#[must_use]
pub fn known_url(name: &str) -> Option<&'static str> {
    KNOWN.iter().find(|(n, _)| *n == name).map(|(_, url)| *url)
}

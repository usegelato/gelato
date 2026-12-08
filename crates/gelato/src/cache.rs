//! The download cache, named like Scoop's (`<app>#<version>#<url-hash><ext>`) so the two
//! share it. Gelato keeps only downloads of installed versions and of the versions they
//! replaced (for `rollback`).

use std::path::{Path, PathBuf};

use anyhow::Result;
use sha2::{Digest, Sha256};

/// A file in the cache.
#[derive(Debug, Clone)]
pub struct Entry {
    pub app: String,
    pub version: String,
    pub path: PathBuf,
    pub size: u64,
}

#[must_use]
pub fn path(cache: &Path, app: &str, version: &str, url: &str) -> PathBuf {
    let digest = Sha256::digest(url.as_bytes());
    let short = crate::hash::hex(&digest[..4]);
    cache.join(format!("{app}#{version}#{}{}", &short[..7], extension(url)))
}

/// `[System.IO.Path]::GetExtension($url)`, with characters Windows forbids in names (and control
/// characters) replaced.
fn extension(url: &str) -> String {
    let name = url.rsplit(['/', '\\']).next().unwrap_or(url);
    match name.rfind('.') {
        Some(i) if i + 1 < name.len() => name[i..]
            .chars()
            .map(|c| {
                if c.is_control() || "?*:<>|\"".contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect(),
        _ => String::new(),
    }
}

pub fn list(cache: &Path) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let Ok(dir) = std::fs::read_dir(cache) else {
        return Ok(entries);
    };
    for entry in dir {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let mut parts = name.splitn(3, '#');
        let (Some(app), Some(version), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let metadata = entry.metadata()?;
        if metadata.is_file() {
            entries.push(Entry {
                app: app.to_owned(),
                version: version.to_owned(),
                path: entry.path(),
                size: metadata.len(),
            });
        }
    }
    entries.sort_by(|a, b| (&a.app, &a.version).cmp(&(&b.app, &b.version)));
    Ok(entries)
}

/// Deletes an app's cached downloads except those of the versions in `keep`; returns the bytes
/// freed.
pub fn prune(cache: &Path, app: &str, keep: &[&str]) -> Result<u64> {
    prune_from(&list(cache)?, app, keep)
}

/// Like [`prune`], using an already-listed cache snapshot to avoid re-scanning `cache` per app.
pub fn prune_from(entries: &[Entry], app: &str, keep: &[&str]) -> Result<u64> {
    let mut freed = 0;
    for entry in entries {
        if entry.app.eq_ignore_ascii_case(app) && !keep.contains(&entry.version.as_str()) {
            std::fs::remove_file(&entry.path)?;
            freed += entry.size;
        }
    }
    Ok(freed)
}

/// `1.2 MB`
#[must_use]
#[expect(clippy::cast_precision_loss, reason = "sizes are only displayed")]
pub fn human_size(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if size < 1024.0 || unit == "GB" {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{size:.1} {unit}")
            };
        }
        size /= 1024.0;
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_scoop() {
        // Expected names computed with Scoop 0.6's `cache_path`.
        let p = path(
            Path::new("C:\\c"),
            "7zip",
            "24.09",
            "https://www.7-zip.org/a/7z2409-arm64.exe#/dl.7z",
        );
        assert_eq!(p, Path::new("C:\\c\\7zip#24.09#11a5886.7z"));
        let url = "https://github.com/git-for-windows/git/releases/download/v2.47.1.windows.1/PortableGit-2.47.1-64-bit.7z.exe#/dl.7z_";
        assert_eq!(
            path(Path::new("C:\\c"), "git", "2.47.1", url),
            Path::new("C:\\c\\git#2.47.1#882e06e.7z_")
        );
        assert_eq!(extension("https://x/a.zip?raw=true"), ".zip_raw=true");
        assert_eq!(extension("https://x/download"), "");
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
    }

    /// Found by `cache_names_round_trip`: a NUL in the URL made the cache file unwritable.
    #[test]
    fn control_characters_in_urls_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path(), "0", "A", "https://x/.\0\t");
        assert!(file.to_string_lossy().ends_with(".__"));
        std::fs::write(&file, b"x").unwrap();
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// A cached download is listed under the app and version it was saved for.
        #[test]
        fn cache_names_round_trip(
            app in r"[a-zA-Z0-9_.-]{1,12}",
            version in r"[a-zA-Z0-9._+-]{1,12}",
            url in r"https://x/[^#]{0,20}",
        ) {
            proptest::prop_assume!(crate::manifest::validate_name(&app).is_ok());
            proptest::prop_assume!(crate::manifest::validate_version(&version).is_ok());
            let dir = tempfile::tempdir().unwrap();
            let file = path(dir.path(), &app, &version, &url);
            proptest::prop_assert_eq!(file.parent(), Some(dir.path()));
            std::fs::write(&file, b"x").unwrap();
            let entries = list(dir.path()).unwrap();
            proptest::prop_assert_eq!(entries.len(), 1);
            proptest::prop_assert_eq!(&entries[0].app, &app);
            proptest::prop_assert_eq!(&entries[0].version, &version);
        }
    }
}

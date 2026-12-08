//! Installed apps: `apps\<app>\current` with Scoop's `scoop-manifest.json` and
//! `scoop-install.json` receipts. Apps installed by Scoop (with `current` as a junction to a
//! version directory) read the same way.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::layout::Layout;
use crate::manifest::{Arch, Manifest, validate_name};

pub const MANIFEST_FILE: &str = "scoop-manifest.json";
pub const INFO_FILE: &str = "scoop-install.json";
/// The version an update replaced, for `rollback`.
pub const PREVIOUS_FILE: &str = "gelato-previous.json";
const LEGACY_MANIFEST_FILE: &str = "manifest.json";
const LEGACY_INFO_FILE: &str = "install.json";

/// `scoop-install.json`: where an app came from and how it was installed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstallInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    /// Manifest URL or path, for apps not installed from a bucket.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold: bool,
    /// Installed only because other apps need it: it goes when none of them does anymore.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dependency: bool,
    /// SHA-256 of the manifest scripts the user approved (untrusted buckets only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_scripts: Option<String>,
    /// Keys written by other tools, kept as they are.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl InstallInfo {
    #[must_use]
    pub fn arch(&self) -> Option<Arch> {
        self.architecture
            .as_deref()
            .and_then(|a| Arch::parse(a).ok())
    }
}

/// `gelato-previous.json`: the manifest and receipt of the version the last update replaced.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Previous {
    pub manifest: Value,
    pub install: InstallInfo,
}

impl Previous {
    #[must_use]
    pub fn version(&self) -> Option<&str> {
        self.manifest.get("version")?.as_str()
    }
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub name: String,
    /// `apps\<app>\current`
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// The manifest text as stored.
    pub json: String,
    pub info: InstallInfo,
}

impl Installed {
    #[must_use]
    pub fn version(&self) -> &str {
        &self.manifest.version
    }

    /// The bucket or URL the app came from, for display.
    #[must_use]
    pub fn source(&self) -> &str {
        self.info
            .bucket
            .as_deref()
            .or(self.info.url.as_deref())
            .unwrap_or_default()
    }

    /// When this version was installed: when its manifest was written.
    #[must_use]
    pub fn installed_at(&self) -> Option<jiff::Timestamp> {
        let path = first_existing(&self.dir, &[MANIFEST_FILE, LEGACY_MANIFEST_FILE])?;
        let modified = std::fs::metadata(path).ok()?.modified().ok()?;
        jiff::Timestamp::try_from(modified).ok()
    }

    /// Reads an installed app. `Ok(None)` if it isn't installed.
    pub fn read(layout: &Layout, name: &str) -> Result<Option<Self>> {
        Self::read_inner(layout, name, true)
    }

    fn read_inner(layout: &Layout, name: &str, resolve_case: bool) -> Result<Option<Self>> {
        validate_name(name)?;
        let dir = layout.current(name);
        if !dir.is_dir() {
            return Ok(None);
        }
        let Some(manifest_path) = first_existing(&dir, &[MANIFEST_FILE, LEGACY_MANIFEST_FILE])
        else {
            return Ok(None);
        };
        let json = std::fs::read_to_string(&manifest_path)?;
        let manifest = Manifest::from_json(&json)
            .with_context(|| format!("invalid manifest {}", manifest_path.display()))?;
        let info = match first_existing(&dir, &[INFO_FILE, LEGACY_INFO_FILE]) {
            Some(path) => {
                serde_json::from_str(std::fs::read_to_string(&path)?.trim_start_matches('\u{feff}'))
                    .with_context(|| format!("invalid {}", path.display()))?
            }
            None => InstallInfo::default(),
        };
        let name = if resolve_case {
            dir_name(layout, name)
        } else {
            name.to_owned()
        };
        Ok(Some(Self {
            name,
            dir,
            manifest,
            json,
            info,
        }))
    }

    /// Like [`Installed::read`], but not being installed is an error.
    pub fn get(layout: &Layout, name: &str) -> Result<Self> {
        Self::read(layout, name)?.with_context(|| format!("'{name}' isn't installed"))
    }

    /// All installed apps, sorted by name. Unreadable apps are skipped with a warning.
    pub fn all(layout: &Layout) -> Result<Vec<Self>> {
        let mut apps = Vec::new();
        for name in app_dirs(layout)? {
            // `app_dirs` already read the exact on-disk casing from `read_dir`.
            match Self::read_inner(layout, &name, false) {
                Ok(Some(app)) => apps.push(app),
                Ok(None) => {}
                Err(err) => crate::output::warn(format!("skipping '{name}': {err:#}")),
            }
        }
        apps.sort_by_key(|a| a.name.to_ascii_lowercase());
        Ok(apps)
    }

    pub fn save_info(&self) -> Result<()> {
        write_json(&self.dir.join(INFO_FILE), &self.info)
    }

    /// The version the last update replaced, if gelato recorded one.
    pub fn previous(&self) -> Result<Option<Previous>> {
        read_previous(&self.dir)
    }
}

/// Reads `gelato-previous.json` from an app's version folder.
pub fn read_previous(dir: &Path) -> Result<Option<Previous>> {
    let path = dir.join(PREVIOUS_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("can't read {}", path.display())),
    };
    serde_json::from_str(&text)
        .map(Some)
        .with_context(|| format!("invalid {}", path.display()))
}

/// Names of directories under `apps`, except Scoop's and gelato's own.
pub fn app_dirs(layout: &Layout) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let Ok(entries) = std::fs::read_dir(layout.apps()) else {
        return Ok(names);
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir()
            && !["scoop", "gelato"].contains(&name.as_str())
            // Gelato's working folders, such as the trash of an uninstall.
            && !name.starts_with('.')
            && validate_name(&name).is_ok()
        {
            names.push(name);
        }
    }
    Ok(names)
}

/// The app's directory name as spelled on disk (the user may type it in another case). Asks
/// for the one directory's real path instead of listing `apps`, which `Installed::all` would
/// otherwise do once per app.
fn dir_name(layout: &Layout, name: &str) -> String {
    std::fs::canonicalize(layout.app(name))
        .ok()
        .and_then(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
        // A junctioned app folder resolves to its target's name: keep the typed one then.
        .filter(|on_disk| on_disk.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| name.to_owned())
}

fn first_existing(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    names.iter().map(|n| dir.join(n)).find(|p| p.is_file())
}

/// Writes JSON with Scoop's four-space indentation.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut out, formatter,
    ))?;
    std::fs::write(path, out).with_context(|| format!("can't write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_keep_their_spelling_on_disk() {
        let root = tempfile::tempdir().unwrap();
        let layout = Layout {
            root: root.path().into(),
            cache: root.path().into(),
        };
        let current = layout.current("MyApp");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join(MANIFEST_FILE), r#"{"version": "1.0"}"#).unwrap();

        assert_eq!(Installed::get(&layout, "myapp").unwrap().name, "MyApp");
        assert_eq!(Installed::all(&layout).unwrap()[0].name, "MyApp");
        assert!(Installed::read(&layout, "other").unwrap().is_none());
    }
}

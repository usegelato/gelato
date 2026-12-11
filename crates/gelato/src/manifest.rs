//! Scoop app manifests: the JSON model, architecture resolution and input validation.
//!
//! Everything taken from a manifest that ends up in a path (version, file names, `bin`,
//! `shortcuts`, `persist`) is validated here, so the rest of gelato can trust it.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
use std::path::{Component, Path};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Deserializer};

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub version: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub license: Option<License>,
    #[serde(default)]
    pub depends: List<String>,
    #[serde(default)]
    pub suggest: BTreeMap<String, List<String>>,
    #[serde(default)]
    pub notes: List<String>,
    #[serde(default)]
    pub innosetup: bool,
    #[serde(default)]
    pub cookie: BTreeMap<String, String>,
    pub psmodule: Option<PsModule>,
    #[serde(default)]
    pub persist: List<Pair>,
    #[serde(default)]
    pub architecture: BTreeMap<String, Fields>,
    #[serde(flatten)]
    pub base: Fields,
}

/// Fields that an `architecture` block can override.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Fields {
    #[serde(default)]
    pub url: List<String>,
    #[serde(default)]
    pub hash: List<String>,
    #[serde(default)]
    pub extract_dir: List<String>,
    #[serde(default)]
    pub extract_to: List<String>,
    #[serde(default)]
    pub bin: List<Pair>,
    #[serde(default)]
    pub shortcuts: List<Vec<String>>,
    pub installer: Option<Installer>,
    pub uninstaller: Option<Installer>,
    #[serde(default)]
    pub pre_install: List<String>,
    #[serde(default)]
    pub post_install: List<String>,
    #[serde(default)]
    pub pre_uninstall: List<String>,
    #[serde(default)]
    pub post_uninstall: List<String>,
    #[serde(default)]
    pub env_add_path: List<String>,
    #[serde(default)]
    pub env_set: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Installer {
    pub file: Option<String>,
    #[serde(default)]
    pub args: List<String>,
    #[serde(default)]
    pub keep: bool,
    #[serde(default)]
    pub script: List<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PsModule {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum License {
    Id(String),
    Object { identifier: String },
}

impl fmt::Display for License {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (License::Id(id) | License::Object { identifier: id }) = self;
        f.write_str(id)
    }
}

/// A JSON value that may be a single item or an array of items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List<T>(pub Vec<T>);

impl<T> Default for List<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Deref for List<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for List<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `Many` first: `["a", "b"]` is two items, not one item that happens to be an array.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OneOrMany<T> {
            Many(Vec<T>),
            One(T),
        }
        Ok(match Option::<OneOrMany<T>>::deserialize(deserializer)? {
            None => Self(Vec::new()),
            Some(OneOrMany::Many(items)) => Self(items),
            Some(OneOrMany::One(item)) => Self(vec![item]),
        })
    }
}

/// `bin` and `persist` entries: `"path"` or `["path", "name", ...]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Pair {
    One(String),
    Many(Vec<String>),
}

impl Pair {
    fn parts(&self) -> (&str, Option<&str>, Option<&str>) {
        match self {
            Pair::One(path) => (path, None, None),
            Pair::Many(parts) => (
                parts.first().map_or("", String::as_str),
                parts.get(1).map(String::as_str).filter(|s| !s.is_empty()),
                parts.get(2).map(String::as_str).filter(|s| !s.is_empty()),
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Arch {
    #[value(name = "32bit")]
    X86,
    #[value(name = "64bit")]
    X64,
    #[value(name = "arm64")]
    Arm64,
}

impl Arch {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Arch::X86 => "32bit",
            Arch::X64 => "64bit",
            Arch::Arm64 => "arm64",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "32bit" | "32" | "x86" | "i386" | "386" | "i686" => Arch::X86,
            "64bit" | "64" | "x64" | "amd64" | "x86_64" => Arch::X64,
            "arm64" | "arm" | "aarch64" => Arch::Arm64,
            _ => bail!("invalid architecture: '{s}'"),
        })
    }

    /// The machine's architecture, detected the way Scoop does it.
    #[must_use]
    pub fn system() -> Self {
        if std::env::var_os("ProgramFiles(Arm)").is_some() {
            Arch::Arm64
        } else {
            Arch::X64
        }
    }

    /// Architectures that can run on this one, best first.
    fn fallbacks(self) -> &'static [Arch] {
        match self {
            Arch::Arm64 => &[Arch::Arm64, Arch::X64, Arch::X86],
            Arch::X64 => &[Arch::X64, Arch::X86],
            Arch::X86 => &[Arch::X86],
        }
    }
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A command shim declared by `bin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bin {
    pub target: String,
    pub name: String,
    pub args: Option<String>,
}

/// A Start menu shortcut declared by `shortcuts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    pub target: String,
    pub name: String,
    pub args: Option<String>,
    pub icon: Option<String>,
}

/// A `persist` entry: `source` in the app directory, `target` in the persist directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Persist {
    pub source: String,
    pub target: String,
}

/// An expected download hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hash {
    pub algorithm: HashAlgorithm,
    pub hex: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAlgorithm {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Hash {
    pub fn parse(s: &str) -> Result<Self> {
        let (algorithm, hex) = s.split_once(':').unwrap_or(("sha256", s));
        let algorithm = match algorithm.to_ascii_lowercase().as_str() {
            "md5" => HashAlgorithm::Md5,
            "sha1" => HashAlgorithm::Sha1,
            "sha256" => HashAlgorithm::Sha256,
            "sha512" => HashAlgorithm::Sha512,
            other => bail!("unsupported hash type '{other}'"),
        };
        let hex = hex.trim().to_ascii_lowercase();
        let len = match algorithm {
            HashAlgorithm::Md5 => 32,
            HashAlgorithm::Sha1 => 40,
            HashAlgorithm::Sha256 => 64,
            HashAlgorithm::Sha512 => 128,
        };
        ensure!(
            hex.len() == len && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "malformed hash '{s}'"
        );
        Ok(Self { algorithm, hex })
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.algorithm {
            HashAlgorithm::Md5 => "md5",
            HashAlgorithm::Sha1 => "sha1",
            HashAlgorithm::Sha256 => "sha256",
            HashAlgorithm::Sha512 => "sha512",
        };
        write!(f, "{name}:{}", self.hex)
    }
}

/// One file to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    /// Name of the file in the app directory (a `#/name` fragment renames it).
    pub file_name: String,
    pub hash: Option<Hash>,
}

impl Manifest {
    pub fn from_json(json: &str) -> Result<Self> {
        let manifest: Self = serde_json::from_str(json.trim_start_matches('\u{feff}'))?;
        validate_version(&manifest.version)?;
        Ok(manifest)
    }

    /// The best architecture this manifest supports on `preferred`, if any.
    #[must_use]
    pub fn supported_arch(&self, preferred: Arch) -> Option<Arch> {
        preferred.fallbacks().iter().copied().find(|&arch| {
            // A manifest without an arm64 block hasn't been built for arm64: use x64 emulation.
            if arch == Arch::Arm64 && !self.architecture.contains_key(arch.as_str()) {
                return false;
            }
            !self.fields(arch).url.is_empty()
        })
    }

    /// The fields for `arch`: the architecture block's value where set, else the generic one.
    #[must_use]
    pub fn fields(&self, arch: Arch) -> Fields {
        fn pick<T: Clone>(over: &List<T>, base: &List<T>) -> List<T> {
            if over.is_empty() { base } else { over }.clone()
        }
        let Some(over) = self.architecture.get(arch.as_str()) else {
            return self.base.clone();
        };
        let base = &self.base;
        Fields {
            url: pick(&over.url, &base.url),
            hash: pick(&over.hash, &base.hash),
            extract_dir: pick(&over.extract_dir, &base.extract_dir),
            extract_to: pick(&over.extract_to, &base.extract_to),
            bin: pick(&over.bin, &base.bin),
            shortcuts: pick(&over.shortcuts, &base.shortcuts),
            installer: over.installer.clone().or_else(|| base.installer.clone()),
            uninstaller: over
                .uninstaller
                .clone()
                .or_else(|| base.uninstaller.clone()),
            pre_install: pick(&over.pre_install, &base.pre_install),
            post_install: pick(&over.post_install, &base.post_install),
            pre_uninstall: pick(&over.pre_uninstall, &base.pre_uninstall),
            post_uninstall: pick(&over.post_uninstall, &base.post_uninstall),
            env_add_path: pick(&over.env_add_path, &base.env_add_path),
            env_set: if over.env_set.is_empty() {
                &base.env_set
            } else {
                &over.env_set
            }
            .clone(),
        }
    }

    /// Persisted paths, validated.
    pub fn persist(&self) -> Result<Vec<Persist>> {
        self.persist
            .iter()
            .map(|pair| {
                let (source, target, _) = pair.parts();
                let source = source.trim_end_matches(['/', '\\']);
                let target = target.unwrap_or(source);
                relative_path(source).context("invalid persist source")?;
                relative_path(target).context("invalid persist target")?;
                Ok(Persist {
                    source: source.to_owned(),
                    target: target.to_owned(),
                })
            })
            .collect()
    }
}

impl Fields {
    pub fn downloads(&self) -> Result<Vec<Download>> {
        self.url
            .iter()
            .enumerate()
            .map(|(i, url)| {
                let file_name = url_file_name(url)?;
                let hash = self.hash.get(i).map(|h| Hash::parse(h)).transpose()?;
                Ok(Download {
                    url: url.clone(),
                    file_name,
                    hash,
                })
            })
            .collect()
    }

    pub fn bins(&self) -> Result<Vec<Bin>> {
        self.bin
            .iter()
            .map(|pair| {
                let (target, name, args) = pair.parts();
                ensure!(!target.is_empty(), "empty bin entry");
                let name = match name {
                    Some(name) => name.to_owned(),
                    None => file_stem(target),
                };
                file_name(&name).with_context(|| format!("invalid shim name '{name}'"))?;
                Ok(Bin {
                    target: target.to_owned(),
                    name,
                    args: args.map(str::to_owned),
                })
            })
            .collect()
    }

    pub fn shortcuts(&self) -> Result<Vec<Shortcut>> {
        self.shortcuts
            .iter()
            .map(|parts| {
                // Targets and icons are only pointed at, so they may lie outside the app
                // (mqtt-spy links to the shims directory); the name is where gelato writes.
                let [target, name, rest @ ..] = parts.as_slice() else {
                    bail!("invalid shortcut {parts:?}: needs a target and a name");
                };
                relative_path(name).with_context(|| format!("invalid shortcut name '{name}'"))?;
                let icon = rest.get(1).filter(|s| !s.is_empty()).cloned();
                Ok(Shortcut {
                    target: target.clone(),
                    name: name.clone(),
                    args: rest.first().filter(|s| !s.is_empty()).cloned(),
                    icon,
                })
            })
            .collect()
    }

    /// `env_add_path` entries, validated to stay inside the app directory.
    pub fn env_add_path(&self) -> Result<Vec<String>> {
        self.env_add_path
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| {
                relative_path(p).with_context(|| format!("invalid env_add_path '{p}'"))?;
                Ok(p.clone())
            })
            .collect()
    }

    /// Whether any install or uninstall step runs PowerShell from the manifest.
    #[must_use]
    pub fn has_scripts(&self) -> bool {
        !self.scripts().is_empty()
    }

    /// All script lines, for review and for detecting which helpers they call.
    #[must_use]
    pub fn scripts(&self) -> String {
        let installer_scripts = [&self.installer, &self.uninstaller]
            .into_iter()
            .flatten()
            .flat_map(|i| i.script.iter());
        [
            &self.pre_install,
            &self.post_install,
            &self.pre_uninstall,
            &self.post_uninstall,
        ]
        .into_iter()
        .flat_map(|s| s.iter())
        .chain(installer_scripts)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
    }

    /// Whether the install scripts (`pre_install`, the installer's, `post_install`) refuse to
    /// run without administrator rights. See [`refuses_non_admin`].
    #[must_use]
    pub fn install_needs_admin(&self) -> bool {
        refuses_non_admin(
            &self.pre_install,
            self.installer.as_ref(),
            &self.post_install,
        )
    }

    /// Whether the uninstall scripts refuse to run without administrator rights.
    #[must_use]
    pub fn uninstall_needs_admin(&self) -> bool {
        refuses_non_admin(
            &self.pre_uninstall,
            self.uninstaller.as_ref(),
            &self.post_uninstall,
        )
    }
}

/// Whether scripts check that they aren't run as administrator and stop, as the nonportable
/// bucket's do with `if (!(is_admin)) { error '...'; break }` or `if (-not (is_admin))
/// { abort '...' }`.
fn refuses_non_admin(pre: &[String], installer: Option<&Installer>, post: &[String]) -> bool {
    static NOT_ADMIN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)(!|-not\s*)\(\s*is_admin\s*\)").expect("valid regex")
    });
    pre.iter()
        .chain(installer.into_iter().flat_map(|i| i.script.iter()))
        .chain(post)
        .any(|line| NOT_ADMIN.is_match(line))
}

/// Where to read what's new in a manifest's version: the GitHub release its download comes
/// from, else the releases of the GitHub project its `checkver` or homepage names. `None` for
/// projects not on GitHub.
#[must_use]
pub fn release_notes(json: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Urls {
        #[serde(default)]
        url: List<String>,
    }
    #[derive(Deserialize)]
    struct Sources {
        homepage: Option<String>,
        checkver: Option<serde_json::Value>,
        #[serde(default)]
        url: List<String>,
        #[serde(default)]
        architecture: BTreeMap<String, Urls>,
    }
    static RELEASE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^https://github\.com/([^/]+/[^/]+)/releases/download/([^/]+)/")
            .expect("valid regex")
    });
    static REPO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^https://(?:api\.github\.com/repos|github\.com)/([^/#?]+/[^/#?]+)")
            .expect("valid regex")
    });
    let sources: Sources = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
    let downloads = sources
        .url
        .iter()
        .chain(sources.architecture.values().flat_map(|a| a.url.iter()));
    for url in downloads {
        if let Some(c) = RELEASE.captures(url) {
            return Some(format!(
                "https://github.com/{}/releases/tag/{}",
                &c[1], &c[2]
            ));
        }
    }
    let checkver = sources.checkver.as_ref();
    let candidates = [
        checkver
            .and_then(|c| c.get("github"))
            .and_then(|v| v.as_str()),
        checkver.and_then(|c| c.get("url")).and_then(|v| v.as_str()),
        sources.homepage.as_deref(),
    ];
    candidates.into_iter().flatten().find_map(|url| {
        let repo = REPO.captures(url)?[1].trim_end_matches(".git").to_owned();
        Some(format!("https://github.com/{repo}/releases"))
    })
}

/// Scoop allows letters, digits, `.`, `-`, `+` and `_`; anything else could escape a path.
pub fn validate_version(version: &str) -> Result<()> {
    ensure!(
        !version.is_empty()
            && version != "."
            && version != ".."
            && version
                .chars()
                .all(|c| c.is_alphanumeric() || "._-+".contains(c)),
        "unsupported version '{version}'"
    );
    Ok(())
}

/// App and bucket names: Scoop's `[a-zA-Z0-9-_.]+`.
pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name != "."
            && name != ".."
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
        "invalid name '{name}'"
    );
    Ok(())
}

/// The local file name for a download URL, like Scoop's `url_filename`: the last path segment
/// (so a `#/name.ext` fragment wins) without a query string.
pub fn url_file_name(url: &str) -> Result<String> {
    let last = url.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = last.split('?').next().unwrap_or_default();
    file_name(name).with_context(|| format!("can't derive a file name from '{url}'"))?;
    Ok(name.to_owned())
}

/// A single, plain file name.
fn file_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !name.chars().any(char::is_control),
        "'{name}' is not a plain file name"
    );
    Ok(())
}

/// A relative path that can't escape the directory it is joined to.
fn relative_path(path: &str) -> Result<()> {
    ensure!(!path.is_empty(), "empty path");
    ensure!(!path.contains(':'), "'{path}' is not a relative path");
    let escapes = Path::new(path)
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir));
    ensure!(!escapes, "'{path}' leaves its directory");
    Ok(())
}

/// File name without its last extension, like Scoop's `strip_ext (fname $path)`.
fn file_stem(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
        _ => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: &str) -> Manifest {
        Manifest::from_json(json).unwrap()
    }

    #[test]
    fn list_accepts_one_or_many() {
        let m = manifest(
            r#"{"version":"1","url":"https://x/a.zip","bin":["a.exe",["b.exe","bee","--x"]]}"#,
        );
        assert_eq!(m.base.url.0, ["https://x/a.zip"]);
        let bins = m.base.bins().unwrap();
        assert_eq!(
            bins[0],
            Bin {
                target: "a.exe".into(),
                name: "a".into(),
                args: None
            }
        );
        assert_eq!(
            bins[1],
            Bin {
                target: "b.exe".into(),
                name: "bee".into(),
                args: Some("--x".into())
            }
        );
    }

    #[test]
    fn architecture_overrides_field_by_field() {
        let m = manifest(
            r#"{"version":"1","bin":"tool.exe","architecture":{
                "64bit":{"url":"https://x/64.zip","hash":"md5:00000000000000000000000000000000"},
                "arm64":{"url":"https://x/arm.zip","bin":"arm.exe"}}}"#,
        );
        assert_eq!(m.supported_arch(Arch::Arm64), Some(Arch::Arm64));
        assert_eq!(m.fields(Arch::Arm64).bin.len(), 1);
        assert_eq!(m.fields(Arch::Arm64).bins().unwrap()[0].name, "arm");
        assert_eq!(m.fields(Arch::X64).bins().unwrap()[0].name, "tool");
        assert_eq!(m.supported_arch(Arch::X86), None);
    }

    #[test]
    fn finds_scripts_that_refuse_to_run_without_admin_rights() {
        let fields = |json: &str| manifest(json).fields(Arch::X64);
        // The forms the nonportable bucket uses.
        let installer = fields(
            r#"{"version":"1","installer":{"script":[
                "if (!(is_admin)) {","    error \"Administrator rights are required\"","    break","}"]}}"#,
        );
        assert!(installer.install_needs_admin());
        assert!(!installer.uninstall_needs_admin());
        let pre = fields(
            r#"{"version":"1","pre_install":"if(!(is_admin)) { error 'admin'; break }",
                "pre_uninstall":"if (-not (is_admin)) { abort 'admin' }"}"#,
        );
        assert!(pre.install_needs_admin());
        assert!(pre.uninstall_needs_admin());
        // Asking is fine; only refusing a non-admin counts.
        let asks = fields(r#"{"version":"1","post_install":"if (is_admin) { warn 'global' }"}"#);
        assert!(!asks.install_needs_admin());
    }

    #[test]
    fn arm64_falls_back_to_emulation() {
        let generic = manifest(r#"{"version":"1","url":"https://x/a.zip"}"#);
        assert_eq!(generic.supported_arch(Arch::Arm64), Some(Arch::X64));
        let x86_only =
            manifest(r#"{"version":"1","architecture":{"32bit":{"url":"https://x/a.zip"}}}"#);
        assert_eq!(x86_only.supported_arch(Arch::Arm64), Some(Arch::X86));
    }

    #[test]
    fn url_file_names() {
        assert_eq!(
            url_file_name("https://x/dl/app-1.0.zip").unwrap(),
            "app-1.0.zip"
        );
        assert_eq!(
            url_file_name("https://x/dl?id=1#/app.7z").unwrap(),
            "app.7z"
        );
        assert_eq!(
            url_file_name("https://x/file.zip?raw=true").unwrap(),
            "file.zip"
        );
        assert!(url_file_name("https://x/").is_err());
        assert!(url_file_name("https://x/a#/..").is_err());
    }

    #[test]
    fn rejects_paths_that_escape() {
        let m = manifest(r#"{"version":"1","bin":[["a.exe","..\\evil"]],"persist":"C:\\Windows"}"#);
        assert!(m.base.bins().is_err());
        assert!(m.persist().is_err());
        assert!(Manifest::from_json(r#"{"version":"..\\x"}"#).is_err());
    }

    #[test]
    fn release_notes_come_from_github() {
        let notes = |json: &str| release_notes(json);
        assert_eq!(
            notes(
                r#"{"version":"1","architecture":{"64bit":{"url":"https://github.com/o/r/releases/download/v1.2/x.zip"}}}"#
            )
            .as_deref(),
            Some("https://github.com/o/r/releases/tag/v1.2")
        );
        assert_eq!(
            notes(r#"{"version":"1","url":"https://x/a.zip","checkver":{"github":"https://github.com/o/r"}}"#)
                .as_deref(),
            Some("https://github.com/o/r/releases")
        );
        assert_eq!(
            notes(
                r#"{"version":"1","checkver":{"url":"https://api.github.com/repos/o/r/releases/latest","jsonpath":"$.tag_name"}}"#
            )
            .as_deref(),
            Some("https://github.com/o/r/releases")
        );
        assert_eq!(
            notes(r#"{"version":"1","homepage":"https://github.com/o/r.git","checkver":"github"}"#)
                .as_deref(),
            Some("https://github.com/o/r/releases")
        );
        assert_eq!(
            notes(r#"{"version":"1","homepage":"https://example.com"}"#),
            None
        );
        assert_eq!(notes("not json"), None);
    }

    #[test]
    fn hashes() {
        let sha = "a".repeat(64);
        assert_eq!(Hash::parse(&sha).unwrap().algorithm, HashAlgorithm::Sha256);
        assert_eq!(
            Hash::parse(&format!("SHA1:{}", "B".repeat(40)))
                .unwrap()
                .hex,
            "b".repeat(40)
        );
        assert!(Hash::parse("sha256:abc").is_err());
        assert!(Hash::parse(&format!("crc32:{sha}")).is_err());
    }

    proptest::proptest! {
        /// Whatever a URL looks like, the download is saved under a plain file name.
        #[test]
        fn url_file_names_are_plain(url in r"https?://[a-z.]{1,8}(/[^/]{0,12}){0,3}(\?[^#]{0,8})?(#/[^/]{0,8})?") {
            if let Ok(name) = url_file_name(&url) {
                proptest::prop_assert!(file_name(&name).is_ok());
                proptest::prop_assert!(!name.contains(['/', '\\', '?']));
            }
        }

        /// An accepted relative path never leaves the directory it is joined to.
        #[test]
        fn relative_paths_stay_inside(path in r"[a-z.:/\\]{0,16}") {
            if relative_path(&path).is_ok() {
                let base = Path::new(r"C:\app");
                let joined = base.join(&path);
                proptest::prop_assert!(joined.starts_with(base));
                proptest::prop_assert!(!joined.components().any(|c| matches!(c, Component::ParentDir)));
            }
        }

        #[test]
        fn names_and_versions_are_safe_path_segments(text in r"\PC{0,12}") {
            for valid in [validate_name(&text).is_ok(), validate_version(&text).is_ok()] {
                if valid {
                    proptest::prop_assert!(file_name(&text).is_ok());
                    proptest::prop_assert!(relative_path(&text).is_ok());
                }
            }
        }
    }

    fn scoop_root() -> std::path::PathBuf {
        std::env::var_os("SCOOP").map_or_else(
            || {
                std::path::PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE"))
                    .join("scoop")
            },
            std::path::PathBuf::from,
        )
    }

    /// Parses every manifest in the local Scoop/gelato installation's buckets (`$env:SCOOP` or
    /// `~\scoop`), whether bare git clones or worktrees. Opt-in, because it reads machine state:
    /// `cargo test -- --ignored all_local_manifests`.
    #[test]
    #[ignore = "reads the local Scoop installation"]
    fn all_local_manifests_parse_and_resolve() {
        let root = scoop_root();
        let layout = crate::layout::Layout {
            cache: root.join("cache"),
            root,
        };
        let mut failures = Vec::new();
        let mut count = 0;
        for bucket in crate::bucket::Bucket::all(&layout).unwrap() {
            let entries = bucket
                .scan_matching(4, &|_| true, &|_| true, &|name, bytes, _| {
                    Some((name.to_owned(), bytes.to_vec()))
                })
                .unwrap();
            for (name, bytes) in entries {
                count += 1;
                let result = String::from_utf8(bytes)
                    .map_err(anyhow::Error::from)
                    .and_then(|json| Manifest::from_json(&json))
                    .and_then(|m| {
                        for arch in [Arch::Arm64, Arch::X64, Arch::X86] {
                            let Some(arch) = m.supported_arch(arch) else {
                                continue;
                            };
                            let fields = m.fields(arch);
                            fields.downloads()?;
                            fields.bins()?;
                            fields.shortcuts()?;
                            fields.env_add_path()?;
                        }
                        m.persist()?;
                        Ok(())
                    });
                if let Err(err) = result {
                    failures.push(format!("{}/{name}: {err:#}", bucket.name));
                }
            }
        }
        assert!(count > 0, "no manifests found");
        assert!(
            failures.is_empty(),
            "{} of {count} failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}

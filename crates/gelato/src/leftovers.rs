//! Finds user-data folders an uninstalled app left behind outside Scoop (`%APPDATA%`,
//! `%LOCALAPPDATA%`, `%LOCALAPPDATA%\Programs`, and dotfiles in `%USERPROFILE%`).
//!
//! Matches are conservative and never auto-deleted without confirmation (or `--yes`):
//! exact/normalized app, binary and shortcut names, reverse-DNS bundle IDs (`com.rclone.ui`),
//! and `.WebView2` folders, excluding anything that matches a still-installed app or a
//! protected system folder.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::installed::Installed;
use crate::manifest::Arch;

/// A candidate leftover folder or file outside Scoop, with its total byte size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub path: PathBuf,
    pub size: u64,
}

/// Top-level folder names under AppData/home that gelato must never propose deleting.
const PROTECTED: &[&str] = &[
    "microsoft",
    "windows",
    "packages",
    "temp",
    "programs",
    "scoop",
    "gelato",
    "cache",
    "config",
    "local",
    "roaming",
    "common",
    "shared",
    "default",
    "public",
];

/// Reverse-DNS top-level prefixes stripped when matching bundle IDs like `com.rclone.ui`.
const REVERSE_DNS_TLDS: &[&str] = &[
    "com", "org", "net", "io", "dev", "app", "me", "co", "de", "eu", "uk", "gg", "ai", "sh", "xyz",
];

/// Generic hosting and multi-product vendor domains whose bare hostnames don't identify one app.
const GENERIC_HOSTS: &[&str] = &[
    "github.com",
    "gitlab.com",
    "sourceforge.net",
    "bitbucket.org",
    "codeberg.org",
    "npmjs.com",
    "pypi.org",
    "crates.io",
    "microsoft.com",
    "google.com",
    "apache.org",
    "gnu.org",
    "jetbrains.com",
    "mozilla.org",
    "kde.org",
    "gnome.org",
    "adobe.com",
    "oracle.com",
    "apple.com",
    "autodesk.com",
    "hashicorp.com",
];

/// Scans the user's standard data locations for folders likely belonging to `app`,
/// excluding anything that matches one of `still_installed`.
#[must_use]
pub fn find(app: &Installed, arch: Arch, still_installed: &[Installed]) -> Vec<Leftover> {
    let mut roots: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(roaming) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        roots.push((PathBuf::from(roaming), false));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        let local = PathBuf::from(local);
        roots.push((local.clone(), false));
        roots.push((local.join("Programs"), false));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        // In USERPROFILE, only inspect dotfiles/dotdirs (e.g. `.rclone-ui`).
        roots.push((PathBuf::from(home), true));
    }
    find_in_roots(app, arch, still_installed, &roots)
}

/// Scans `roots`, where each `(dir, dotfiles_only)` pair is checked one level deep.
#[must_use]
pub fn find_in_roots(
    app: &Installed,
    arch: Arch,
    still_installed: &[Installed],
    roots: &[(PathBuf, bool)],
) -> Vec<Leftover> {
    let target = Signatures::for_app(app, arch);
    let protected_installed = Signatures::for_apps(still_installed);
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    for (root, dotfiles_only) in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // Never touch symlinks/junctions.
            if file_type.is_symlink() {
                continue;
            }
            let raw_name = entry.file_name().to_string_lossy().into_owned();
            if *dotfiles_only && !raw_name.starts_with('.') {
                continue;
            }
            let candidate = raw_name.trim_start_matches('.');
            if candidate.is_empty() || is_protected(candidate) {
                continue;
            }
            if !target.matches(candidate) || protected_installed.matches(candidate) {
                continue;
            }
            let path = entry.path();
            if seen.insert(path.clone()) {
                let size = entry_size(&path);
                found.push(Leftover { path, size });
            }
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

struct Signatures {
    /// Exact lowercase names (e.g. `rclone-ui`, `rclone ui`, `com.rcloneui`).
    exact: HashSet<String>,
    /// Alphanumeric-only lowercase names of length >= 4 (e.g. `rcloneui`).
    normalized: HashSet<String>,
}

impl Signatures {
    fn for_app(app: &Installed, arch: Arch) -> Self {
        let mut sig = Self {
            exact: HashSet::new(),
            normalized: HashSet::new(),
        };
        sig.add_app(app, arch);
        sig
    }

    fn for_apps(apps: &[Installed]) -> Self {
        let mut sig = Self {
            exact: HashSet::new(),
            normalized: HashSet::new(),
        };
        for app in apps {
            let arch = app.info.arch().unwrap_or_else(Arch::system);
            sig.add_app(app, arch);
        }
        sig
    }

    fn add_app(&mut self, app: &Installed, arch: Arch) {
        self.add(&app.name);
        let fields = app.manifest.fields(arch);
        if let Ok(bins) = fields.bins() {
            for bin in bins {
                self.add(&bin.name);
                if let Some(stem) = Path::new(&bin.target).file_stem() {
                    self.add(&stem.to_string_lossy());
                }
            }
        }
        if let Ok(shortcuts) = fields.shortcuts() {
            for shortcut in shortcuts {
                // Use the last path segment (e.g. "Sub\\Rclone UI" -> "Rclone UI").
                let name = shortcut
                    .name
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&shortcut.name);
                self.add(name);
            }
        }
        if let Some(homepage) = app.manifest.homepage.as_deref()
            && let Some(reversed) = reversed_homepage_host(homepage)
        {
            self.exact.insert(reversed);
        }
    }

    fn add(&mut self, raw: &str) {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.len() < 2 || is_protected(&lower) {
            return;
        }
        self.exact.insert(lower.clone());
        let norm = normalize(&lower);
        if norm.len() >= 4 && !is_protected(&norm) {
            self.normalized.insert(norm);
        }
    }

    fn matches(&self, candidate: &str) -> bool {
        let lower = candidate.trim().to_ascii_lowercase();
        let lower = strip_webview_suffix(&lower);
        if self.exact.contains(lower) {
            return true;
        }
        let norm = normalize(lower);
        if norm.len() >= 4 && self.normalized.contains(&norm) {
            return true;
        }
        // Reverse-DNS bundle IDs like `com.rclone.ui` -> strip `com.` -> `rcloneui`.
        if let Some(rest) = strip_reverse_dns_tld(lower) {
            if self.exact.contains(rest) {
                return true;
            }
            let rest_norm = normalize(rest);
            if rest_norm.len() >= 4 && self.normalized.contains(&rest_norm) {
                return true;
            }
        }
        false
    }
}

fn is_protected(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    PROTECTED.contains(&lower.as_str())
}

fn normalize(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).collect()
}

fn strip_webview_suffix(s: &str) -> &str {
    s.strip_suffix(".exe.webview2")
        .or_else(|| s.strip_suffix(".webview2"))
        .unwrap_or(s)
}

fn strip_reverse_dns_tld(s: &str) -> Option<&str> {
    let (first, rest) = s.split_once('.')?;
    if REVERSE_DNS_TLDS.contains(&first) && !rest.is_empty() {
        Some(rest)
    } else {
        None
    }
}

/// Turns a dedicated app homepage (`https://rcloneui.com/docs`) into its reverse-DNS form
/// (`com.rcloneui`), skipping generic hosting domains like `github.com`.
fn reversed_homepage_host(url: &str) -> Option<String> {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = without_scheme
        .split(['/', '?', '#', ':'])
        .next()?
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !host.contains('.')
        || GENERIC_HOSTS
            .iter()
            .any(|g| host == *g || host.ends_with(&format!(".{g}")))
    {
        return None;
    }
    let parts: Vec<&str> = host.split('.').rev().collect();
    Some(parts.join("."))
}

/// Total size of a file or directory (without following symlinks).
fn entry_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if let Ok(m) = entry.metadata() {
                total += m.len();
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installed::InstallInfo;
    use crate::manifest::Manifest;

    fn installed(name: &str, json: &str) -> Installed {
        Installed {
            name: name.to_owned(),
            dir: PathBuf::from(format!(r"C:\scoop\apps\{name}\current")),
            manifest: Manifest::from_json(json).unwrap(),
            json: json.to_owned(),
            info: InstallInfo::default(),
        }
    }

    #[test]
    fn finds_rclone_ui_leftovers_without_touching_rclone() {
        let tmp = tempfile::tempdir().unwrap();
        let roaming = tmp.path().join("roaming");
        let local = tmp.path().join("local");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(roaming.join("com.rclone.ui")).unwrap();
        std::fs::write(roaming.join(r"com.rclone.ui\prefs.json"), b"hello").unwrap();
        std::fs::create_dir_all(local.join("com.rclone.ui")).unwrap();
        std::fs::write(local.join(r"com.rclone.ui\cache.bin"), b"0123456789").unwrap();
        std::fs::create_dir_all(local.join("Rclone UI.exe.WebView2")).unwrap();
        std::fs::create_dir_all(local.join("rclone")).unwrap();
        std::fs::create_dir_all(roaming.join("Microsoft")).unwrap();
        std::fs::create_dir_all(home.join(".rclone-ui")).unwrap();
        std::fs::create_dir_all(home.join("rclone-ui")).unwrap(); // non-dotfile in home: ignored

        let app = installed(
            "rclone-ui",
            r#"{
                "version": "3.7.7",
                "homepage": "https://rcloneui.com",
                "bin": [["Rclone UI.exe", "rclone-ui"]],
                "shortcuts": [["Rclone UI.exe", "Rclone UI"]]
            }"#,
        );
        let roots = vec![
            (roaming.clone(), false),
            (local.clone(), false),
            (home.clone(), true),
        ];
        let rclone = installed("rclone", r#"{"version": "1.0"}"#);
        let found = find_in_roots(&app, Arch::X64, &[rclone], &roots);
        let paths: Vec<PathBuf> = found.iter().map(|l| l.path.clone()).collect();

        assert!(paths.contains(&roaming.join("com.rclone.ui")), "{paths:?}");
        assert!(paths.contains(&local.join("com.rclone.ui")), "{paths:?}");
        assert!(
            paths.contains(&local.join("Rclone UI.exe.WebView2")),
            "{paths:?}"
        );
        assert!(paths.contains(&home.join(".rclone-ui")), "{paths:?}");
        assert!(
            !paths.contains(&local.join("rclone")),
            "must not touch rclone"
        );
        assert!(
            !paths.contains(&roaming.join("Microsoft")),
            "must not touch Microsoft"
        );
        assert!(
            !paths.contains(&home.join("rclone-ui")),
            "non-dotfile in home ignored"
        );
        let roaming_entry = found
            .iter()
            .find(|l| l.path == roaming.join("com.rclone.ui"))
            .unwrap();
        assert_eq!(roaming_entry.size, 5);
    }

    #[test]
    fn skips_folders_matching_still_installed_apps_and_generic_hosts() {
        let tmp = tempfile::tempdir().unwrap();
        let roaming = tmp.path().join("roaming");
        std::fs::create_dir_all(roaming.join("com.example.demo")).unwrap();
        std::fs::create_dir_all(roaming.join("other-tool")).unwrap();
        std::fs::create_dir_all(roaming.join("com.github")).unwrap();

        let other = installed(
            "other-tool",
            r#"{"version": "1.0", "homepage": "https://astral.sh/uv"}"#,
        );
        std::fs::create_dir_all(roaming.join("sh.astral")).unwrap();
        let app = installed(
            "demo",
            r#"{
                "version": "1.0",
                "homepage": "https://astral.sh/ruff",
                "bin": ["other-tool.exe"]
            }"#,
        );
        let found = find_in_roots(&app, Arch::X64, &[other], &[(roaming.clone(), false)]);
        let paths: Vec<PathBuf> = found.iter().map(|l| l.path.clone()).collect();
        assert!(!paths.contains(&roaming.join("other-tool")));
        assert!(!paths.contains(&roaming.join("com.github")));
        assert!(
            !paths.contains(&roaming.join("sh.astral")),
            "must not delete shared vendor dir of still-installed sibling"
        );
        assert_eq!(reversed_homepage_host("https://jetbrains.com/idea"), None);
        assert_eq!(
            reversed_homepage_host("https://rcloneui.com/docs"),
            Some("com.rcloneui".into())
        );
        assert_eq!(reversed_homepage_host("https://github.com/a/b"), None);
    }
}

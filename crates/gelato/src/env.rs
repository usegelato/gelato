//! User environment variables (`HKCU\Environment`), as Scoop's `Get-EnvVar`/`Set-EnvVar`/
//! `Add-Path`/`Remove-Path` handle them.

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

use anyhow::{Context, Result};
use windows_registry::{CURRENT_USER, Key, Type};

use crate::layout::Layout;

/// Whether [`set`] or a manifest script changed a variable since the last [`announce_changes`].
static CHANGED: AtomicBool = AtomicBool::new(false);

/// User environment changes made during this gelato process, forwarded to child scripts and
/// installers so a later app sees dependencies' `PATH` and `env_set` immediately.
#[derive(Default)]
struct Session {
    path_added: Vec<String>,
    vars: BTreeMap<String, Option<String>>,
}

static SESSION: LazyLock<Mutex<Session>> = LazyLock::new(Mutex::default);

/// Records that an external script modified `HKCU\Environment`, so [`announce_changes`] broadcasts.
pub fn mark_changed() {
    CHANGED.store(true, Ordering::Relaxed);
}

/// Applies environment changes made earlier in this run (plus `shims`) to a child `command`.
pub fn apply_to(command: &mut Command, layout: &Layout) {
    let session = SESSION.lock().expect("env session poisoned");
    let mut prepend: Vec<String> = session.path_added.clone();
    let shims = layout.shims().display().to_string();
    if !prepend.iter().any(|p| p.eq_ignore_ascii_case(&shims)) {
        prepend.push(shims);
    }
    let current_path = std::env::var("PATH").unwrap_or_default();
    let (_, rest) = split_path(&current_path, &prepend);
    let merged = prepend
        .into_iter()
        .chain(rest)
        .collect::<Vec<_>>()
        .join(";");
    command.env("PATH", merged);
    for (name, value) in &session.vars {
        match value {
            Some(v) => {
                command.env(name, v);
            }
            None => {
                command.env_remove(name);
            }
        }
    }
}

/// `HKCU\Environment`, or the key named by `GELATO_TEST_ENV_KEY` so tests can install apps
/// without touching the real user environment.
fn key() -> Result<Key> {
    let name = std::env::var("GELATO_TEST_ENV_KEY").unwrap_or_else(|_| "Environment".to_owned());
    CURRENT_USER
        .create(&name)
        .with_context(|| format!("can't open HKCU\\{name}"))
}

/// The mutex around every read-change-write of user variables, shared with the `Add-Path`,
/// `Remove-Path` and `Set-EnvVar` of manifest scripts (`prelude.ps1`): with apps installing in
/// parallel, two changes to PATH at once would otherwise lose one.
pub const LOCK: &str = r"Local\gelato-environment";

/// Takes [LOCK]; hold it across a read and the change that depends on it.
pub fn lock() -> Result<crate::sys::NamedLock> {
    crate::sys::NamedLock::acquire(LOCK)
}

/// The raw (unexpanded) value of a user variable.
pub fn get(name: &str) -> Result<Option<String>> {
    let key = key()?;
    Ok(key.get_string(name).ok())
}

/// Sets a user variable, or removes it when `value` is `None` or empty. Values with `%` are
/// stored expandable, as Scoop does; an expandable variable stays expandable.
pub fn set(name: &str, value: Option<&str>) -> Result<()> {
    let _lock = lock()?;
    let key = key()?;
    let cleaned = value.filter(|v| !v.is_empty());
    match cleaned {
        None => {
            if key.get_string(name).is_ok() {
                key.remove_value(name)?;
            }
        }
        Some(value) => {
            let expandable =
                value.contains('%') || matches!(key.get_type(name), Ok(Type::ExpandString));
            if expandable {
                key.set_expand_string(name, value)?;
            } else {
                key.set_string(name, value)?;
            }
        }
    }
    if !name.eq_ignore_ascii_case("PATH") {
        let mut session = SESSION.lock().expect("env session poisoned");
        session
            .vars
            .insert(name.to_owned(), cleaned.map(str::to_owned));
    }
    CHANGED.store(true, Ordering::Relaxed);
    Ok(())
}

/// Tells running programs (Explorer, terminals) about the changes [`set`] made. Called once
/// when the command ends, not per variable: a broadcast takes about 0.2 s.
pub fn announce_changes() {
    if CHANGED.swap(false, Ordering::Relaxed) && std::env::var_os("GELATO_TEST_ENV_KEY").is_none() {
        crate::sys::broadcast_environment_change();
    }
}

/// Puts `dirs` at the front of the user PATH. With `force`, entries already present move to
/// the front; without, nothing changes if all are present. Returns whether PATH changed.
pub fn add_path(dirs: &[String], force: bool) -> Result<bool> {
    let _lock = lock()?;
    {
        let mut session = SESSION.lock().expect("env session poisoned");
        for dir in dirs {
            if !session
                .path_added
                .iter()
                .any(|p| p.eq_ignore_ascii_case(dir))
            {
                session.path_added.push(dir.clone());
            }
        }
    }
    let current = get("PATH")?.unwrap_or_default();
    let (present, others) = split_path(&current, dirs);
    if !force && present.len() == dirs.len() {
        return Ok(false);
    }
    let new = dirs
        .iter()
        .cloned()
        .chain(others)
        .collect::<Vec<_>>()
        .join(";");
    if new == current {
        return Ok(false);
    }
    set("PATH", Some(&new))?;
    Ok(true)
}

/// Removes `dirs` from the user PATH. Returns whether PATH changed.
pub fn remove_path(dirs: &[String]) -> Result<bool> {
    let _lock = lock()?;
    let current = get("PATH")?.unwrap_or_default();
    let (present, others) = split_path(&current, dirs);
    if present.is_empty() {
        return Ok(false);
    }
    set("PATH", Some(&others.join(";")))?;
    Ok(true)
}

/// Whether the user PATH lists `dir`.
pub fn path_contains(dir: &str) -> Result<bool> {
    let current = get("PATH")?.unwrap_or_default();
    Ok(!split_path(&current, &[dir.to_owned()]).0.is_empty())
}

/// Splits PATH into entries matching `dirs` (case-insensitively, ignoring a trailing `\`)
/// and the rest.
fn split_path(path: &str, dirs: &[String]) -> (Vec<String>, Vec<String>) {
    let normalize = |p: &str| p.trim_end_matches('\\').to_lowercase();
    let wanted: Vec<_> = dirs.iter().map(|d| normalize(d)).collect();
    path.split(';')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .partition(|p| wanted.contains(&normalize(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_are_announced_once() {
        CHANGED.store(true, Ordering::Relaxed);
        announce_changes();
        assert!(!CHANGED.load(Ordering::Relaxed));
    }

    #[test]
    fn splits_path_case_insensitively() {
        let (present, others) = split_path(r"C:\a;c:\B\;;C:\c", &[r"C:\b".to_owned()]);
        assert_eq!(present, [r"c:\B\"]);
        assert_eq!(others, [r"C:\a", r"C:\c"]);
    }

    proptest::proptest! {
        /// Splitting only sorts entries into two piles: nothing is lost, reordered or invented.
        #[test]
        fn split_path_partitions(
            entries in proptest::collection::vec(r"[A-Ca-c]:\\[a-c]{0,2}\\?", 0..8),
            dirs in proptest::collection::vec(r"[A-Ca-c]:\\[a-c]{0,2}", 0..3),
        ) {
            let path = entries.join(";");
            let (present, others) = split_path(&path, &dirs);
            let normalize = |p: &str| p.trim_end_matches('\\').to_lowercase();
            let wanted: Vec<_> = dirs.iter().map(|d| normalize(d)).collect();
            proptest::prop_assert!(present.iter().all(|p| wanted.contains(&normalize(p))));
            proptest::prop_assert!(others.iter().all(|p| !wanted.contains(&normalize(p))));
            let kept: Vec<_> = entries.iter().filter(|e| !e.is_empty()).cloned().collect();
            let mut merged = present.clone();
            merged.extend(others.clone());
            merged.sort();
            let mut sorted = kept.clone();
            sorted.sort();
            proptest::prop_assert_eq!(merged, sorted);
            // The others keep their order.
            let order: Vec<_> = kept.into_iter().filter(|e| others.contains(e)).collect();
            proptest::prop_assert_eq!(order, others);
        }
    }
}

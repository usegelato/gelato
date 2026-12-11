//! Updating gelato itself from the GitHub releases of usegelato/gelato.
//!
//! A release has one zip per target (`gelato-<target>.zip` with `gelato.exe` and
//! `gelato-shim.exe`); GitHub's asset digest is required and checked. The running exe is
//! renamed aside (Windows allows renaming a running program) and removed on the next run.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::ctx::Ctx;
use crate::extract::{Method, extract};
use crate::hash::verify;
use crate::manifest::{Hash, HashAlgorithm};
use crate::output::{self, Change};
use crate::version;

/// The release API to update from; the `self_update_url` config overrides it (forks, mirrors).
const LATEST_RELEASE: &str = "https://api.github.com/repos/usegelato/gelato/releases/latest";
const FILES: [&str; 3] = ["gelato.exe", "gelato-shim.exe", "gelato-shim-gui.exe"];

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

fn asset_name() -> String {
    let target = if cfg!(target_arch = "aarch64") {
        "aarch64-pc-windows-msvc"
    } else {
        "x86_64-pc-windows-msvc"
    };
    format!("gelato-{target}.zip")
}

/// Updates gelato if a newer release exists.
pub fn update(ctx: &Ctx) -> Result<()> {
    let source = ctx
        .config
        .get_str("self_update_url")
        .unwrap_or(LATEST_RELEASE);
    let release: Release = match ctx.http()?.get_json(source) {
        Ok(release) => release,
        // No release published (yet): nothing to update to.
        Err(err) if is_not_found(&err) => {
            output::detail("no gelato release is published yet");
            return Ok(());
        }
        Err(err) => return Err(err.context("can't check for a gelato update")),
    };
    let latest = release.tag_name.trim_start_matches('v');
    let running = env!("CARGO_PKG_VERSION");
    if !version::is_newer(latest, running) {
        output::detail(format!("gelato {running} is up to date"));
        return Ok(());
    }
    let wanted = asset_name();
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == wanted)
        .with_context(|| format!("release {latest} has no {wanted}"))?;
    let digest = asset
        .digest
        .as_deref()
        .with_context(|| format!("release {latest} publishes no digest for {wanted}"))?;
    let expected = Hash::parse(digest)?;
    ensure!(
        expected.algorithm == HashAlgorithm::Sha256,
        "unexpected digest type for {wanted}"
    );

    let work = tempfile::Builder::new()
        .prefix("gelato-update-")
        .tempdir()?;
    let zip = work.path().join(&wanted);
    let actual = ctx.http()?.download(
        &asset.browser_download_url,
        &zip,
        &std::collections::BTreeMap::new(),
        expected.algorithm,
        |_, _| {},
    )?;
    verify(&expected, &actual, &wanted)?;
    let unpacked = work.path().join("unpacked");
    extract(&ctx.layout, Method::Zip, &zip, &unpacked, None, &|_, _| {})?;

    let install_dir = std::env::current_exe()?
        .parent()
        .context("gelato.exe has no folder")?
        .to_path_buf();
    for file in FILES {
        ensure!(unpacked.join(file).is_file(), "{wanted} lacks {file}");
    }
    let pairs = FILES.map(|file| (unpacked.join(file), install_dir.join(file)));
    replace_all(&pairs)?;
    output::change(&Change::Updated, "gelato", format!("{running} -> {latest}"));
    // Shims are copies of the launchers: give them the new ones too.
    match crate::link::refresh_shims(&ctx.layout, &install_dir) {
        Ok(count) => output::detail(format!("refreshed {}", output::count(count, "shim"))),
        Err(err) => output::warn(format!(
            "couldn't refresh the shims; `gelato reset *` will: {err:#}"
        )),
    }
    let auto_update = crate::schedule::launcher(ctx);
    if let Err(err) = crate::link::refresh_hidden_launcher(&auto_update, &install_dir) {
        output::warn(format!(
            "couldn't refresh {}: {err:#}",
            auto_update.display()
        ));
    }
    Ok(())
}

fn is_not_found(err: &anyhow::Error) -> bool {
    err.downcast_ref::<reqwest::Error>()
        .and_then(reqwest::Error::status)
        .is_some_and(|s| s == reqwest::StatusCode::NOT_FOUND)
}

/// Puts each `(new, target)` file in place, all or none, so gelato and its shim launcher never
/// end up from different releases. The new files are first copied next to their targets, which
/// leaves only renames for the swap; a failed swap renames the files already swapped back.
fn replace_all(pairs: &[(PathBuf, PathBuf)]) -> Result<()> {
    let remove_staged = || {
        for (_, target) in pairs {
            let _ = std::fs::remove_file(staged(target));
        }
    };
    for (new, target) in pairs {
        if let Err(err) = std::fs::copy(new, staged(target)) {
            remove_staged();
            bail!("can't write {}: {err}", target.display());
        }
    }
    for (i, (_, target)) in pairs.iter().enumerate() {
        if let Err(err) = swap(target) {
            for (_, done) in pairs[..i].iter().rev() {
                let _ = std::fs::remove_file(done);
                let _ = std::fs::rename(leftover(done), done);
            }
            remove_staged();
            return Err(err);
        }
    }
    Ok(())
}

/// Renames `target` aside (Windows allows that for a running program) and its staged copy in.
fn swap(target: &Path) -> Result<()> {
    let aside = leftover(target);
    let _ = std::fs::remove_file(&aside);
    if target.exists() {
        std::fs::rename(target, &aside)
            .with_context(|| format!("can't move {} aside", target.display()))?;
    }
    if let Err(err) = std::fs::rename(staged(target), target) {
        let _ = std::fs::rename(&aside, target);
        bail!("can't write {}: {err}", target.display());
    }
    Ok(())
}

fn leftover(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.old", path.display()))
}

fn staged(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.new", path.display()))
}

/// Deletes files a previous self-update renamed aside or left staged.
pub fn remove_leftovers() {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for file in FILES {
            let _ = std::fs::remove_file(leftover(&dir.join(file)));
            let _ = std::fs::remove_file(staged(&dir.join(file)));
        }
    }
}

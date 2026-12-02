//! Fetches app downloads into the cache, in parallel, verifying hashes as bytes stream in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::cache;
use crate::hash::{file_digest, verify};
use crate::http::Http;
use crate::manifest::{Download, HashAlgorithm};
use crate::output;

const PARALLEL: usize = 6;

pub struct Request {
    pub app: String,
    pub version: String,
    pub download: Download,
    pub cookies: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Reuse cached files (and keep new downloads).
    pub use_cache: bool,
    pub check_hash: bool,
}

/// Makes sure every request is cached and verified; returns the cache paths, in order.
pub fn fetch(
    http: &Http,
    cache_dir: &Path,
    requests: &[Request],
    options: Options,
) -> Result<Vec<PathBuf>> {
    let start = Instant::now();
    let results: Vec<OnceLock<Result<Option<PathBuf>>>> =
        requests.iter().map(|_| OnceLock::new()).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL.min(requests.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(request) = requests.get(i) else {
                        break;
                    };
                    let _ = results[i].set(fetch_one(http, cache_dir, request, options));
                }
            });
        }
    });

    let mut paths = Vec::new();
    let mut downloaded = 0;
    let mut errors = Vec::new();
    for (request, result) in requests.iter().zip(results) {
        match result.into_inner().expect("every request ran") {
            Ok(Some(path)) => {
                downloaded += 1;
                paths.push(path);
            }
            Ok(None) => paths.push(cache::path(
                cache_dir,
                &request.app,
                &request.version,
                &request.download.url,
            )),
            Err(err) => errors.push(format!("{}: {err:#}", request.app)),
        }
    }
    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }
    if downloaded > 0 {
        output::summary(
            format!("Downloaded {}", output::count(downloaded, "file")),
            start.elapsed(),
        );
    }
    Ok(paths)
}

/// Returns `Some(path)` if the file was downloaded, `None` if the cached copy was used.
fn fetch_one(
    http: &Http,
    cache_dir: &Path,
    request: &Request,
    options: Options,
) -> Result<Option<PathBuf>> {
    let Download {
        url,
        file_name,
        hash,
    } = &request.download;
    let path = cache::path(cache_dir, &request.app, &request.version, url);
    if options.check_hash && hash.is_none() {
        bail!("the manifest has no hash for {url}; use --skip-hash-check to install it anyway");
    }
    let algorithm = hash.as_ref().map_or(HashAlgorithm::Sha256, |h| h.algorithm);

    if options.use_cache && path.is_file() {
        match hash {
            Some(expected) if options.check_hash => {
                if file_digest(&path, algorithm)? == expected.hex {
                    return Ok(None);
                }
                output::warn(format!(
                    "cached {file_name} is corrupt; downloading it again"
                ));
                std::fs::remove_file(&path)?;
            }
            _ => return Ok(None),
        }
    }

    std::fs::create_dir_all(cache_dir)
        .with_context(|| format!("can't create {}", cache_dir.display()))?;
    let partial = PathBuf::from(format!("{}.download", path.display()));
    output::detail(format!("downloading {url}"));
    let bar = output::download_bar(&format!("{} {file_name}", request.app));
    let result = http.download(url, &partial, &request.cookies, algorithm, |total, done| {
        if let Some(total) = total {
            output::set_total(&bar, total);
        }
        bar.set_position(done);
    });
    bar.finish_and_clear();
    let verified = result.and_then(|digest| match hash {
        Some(expected) if options.check_hash => verify(expected, &digest, url),
        _ => Ok(()),
    });
    if let Err(err) = verified {
        let _ = std::fs::remove_file(&partial);
        return Err(err);
    }
    std::fs::rename(&partial, &path)?;
    Ok(Some(path))
}

//! Fetches app downloads into the cache, in parallel, verifying hashes as bytes stream in.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};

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

/// Makes sure every request is cached and verified; returns each one's cache path, in order.
/// A failed request doesn't stop the others. Requests for the same cache file are fetched
/// once, so no two threads write the same file.
pub fn fetch(
    http: &Http,
    cache_dir: &Path,
    requests: &[Request],
    options: Options,
) -> Vec<Result<PathBuf>> {
    let start = Instant::now();
    // The first request for each cache file, and which of those each request shares.
    let mut unique: Vec<&Request> = Vec::new();
    let mut shares: Vec<usize> = Vec::with_capacity(requests.len());
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    for request in requests {
        let path = cache::path(
            cache_dir,
            &request.app,
            &request.version,
            &request.download.url,
        );
        shares.push(*seen.entry(path).or_insert_with(|| {
            unique.push(request);
            unique.len() - 1
        }));
    }

    let results: Vec<OnceLock<Result<Fetched>>> = unique.iter().map(|_| OnceLock::new()).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL.min(unique.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(request) = unique.get(i) else {
                        break;
                    };
                    let _ = results[i].set(fetch_one(http, cache_dir, request, options));
                }
            });
        }
    });

    let results: Vec<Result<Fetched>> = results
        .into_iter()
        .map(|result| result.into_inner().expect("every request ran"))
        .collect();
    let downloaded = results
        .iter()
        .filter(|r| r.as_ref().is_ok_and(|f| f.downloaded))
        .count();
    if downloaded > 0 {
        output::summary(
            format!("Downloaded {}", output::count(downloaded, "file")),
            start.elapsed(),
        );
    }
    shares
        .into_iter()
        .map(|i| match &results[i] {
            Ok(fetched) => Ok(fetched.path.clone()),
            Err(err) => Err(anyhow!("{err:#}")),
        })
        .collect()
}

struct Fetched {
    path: PathBuf,
    /// Whether it was downloaded now, rather than found in the cache.
    downloaded: bool,
}

fn fetch_one(
    http: &Http,
    cache_dir: &Path,
    request: &Request,
    options: Options,
) -> Result<Fetched> {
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
                    return Ok(Fetched {
                        path,
                        downloaded: false,
                    });
                }
                output::warn(format!(
                    "cached {file_name} is corrupt; downloading it again"
                ));
                std::fs::remove_file(&path)?;
            }
            _ => {
                return Ok(Fetched {
                    path,
                    downloaded: false,
                });
            }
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
    Ok(Fetched {
        path,
        downloaded: true,
    })
}

//! Fetches app downloads into the cache, in parallel, verifying hashes as bytes stream in.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};

use crate::cache;
use crate::hash::{Mismatch, file_digest, verify};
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
    fetch_with(http, cache_dir, requests, options, |stream| {
        (0..requests.len()).map(|i| stream.wait(i)).collect()
    })
}

/// Like [`fetch`], but lets `consume` start working on earlier requests as soon as their
/// downloads finish while later requests keep downloading in the background.
pub fn fetch_with<T>(
    http: &Http,
    cache_dir: &Path,
    requests: &[Request],
    options: Options,
    consume: impl FnOnce(&Stream<'_>) -> T,
) -> T {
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

    let slots: Vec<(Mutex<Option<Result<Fetched>>>, Condvar)> = unique
        .iter()
        .map(|_| (Mutex::new(None), Condvar::new()))
        .collect();
    let next = AtomicUsize::new(0);
    let stream = Stream {
        slots: &slots,
        shares: &shares,
    };

    let output = std::thread::scope(|scope| {
        for _ in 0..PARALLEL.min(unique.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(request) = unique.get(i) else {
                        break;
                    };
                    let result = fetch_one(http, cache_dir, request, options);
                    let (lock, ready) = &slots[i];
                    *lock.lock().expect("download slot poisoned") = Some(result);
                    ready.notify_all();
                }
            });
        }
        consume(&stream)
    });

    let downloaded = slots
        .iter()
        .filter(|(lock, _)| {
            lock.lock()
                .expect("download slot poisoned")
                .as_ref()
                .is_some_and(|r| r.as_ref().is_ok_and(|f| f.downloaded))
        })
        .count();
    if downloaded > 0 {
        output::summary(
            format!("Downloaded {}", output::count(downloaded, "file")),
            start.elapsed(),
        );
    }
    output
}

/// Handle passed to [`fetch_with`]'s consumer to wait for individual requests in order.
pub struct Stream<'a> {
    slots: &'a [(Mutex<Option<Result<Fetched>>>, Condvar)],
    shares: &'a [usize],
}

impl Stream<'_> {
    /// Blocks until request `index` has finished and returns its cache path.
    pub fn wait(&self, index: usize) -> Result<PathBuf> {
        let (lock, ready) = &self.slots[self.shares[index]];
        let mut guard = lock.lock().expect("download slot poisoned");
        while guard.is_none() {
            guard = ready.wait(guard).expect("download slot poisoned");
        }
        match guard.as_ref().expect("just waited for Some") {
            Ok(fetched) => Ok(fetched.path.clone()),
            // Keep a hash mismatch recognizable: the installer explains it.
            Err(err) => Err(match err.downcast_ref::<Mismatch>() {
                Some(mismatch) => mismatch.clone().into(),
                None => anyhow!("{err:#}"),
            }),
        }
    }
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
                let checking = Instant::now();
                let digest = file_digest(&path, algorithm)?;
                output::detail(format_args!(
                    "{}: {file_name} from the cache, hash checked in {}",
                    request.app,
                    output::duration(checking.elapsed())
                ));
                if digest == expected.hex {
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
    let mut known_total = None;
    let mut received = 0;
    let downloading = Instant::now();
    let result = http.download(url, &partial, &request.cookies, algorithm, |total, done| {
        if total != known_total {
            if let Some(total) = total {
                output::set_total(&bar, total);
            }
            known_total = total;
        }
        received = done;
        bar.set_position(done);
    });
    bar.finish_and_clear();
    if result.is_ok() {
        let took = downloading.elapsed();
        #[expect(clippy::cast_precision_loss, reason = "sizes for people to read")]
        let mb = received as f64 / 1e6;
        let mb_per_s = mb / took.as_secs_f64().max(1e-3);
        output::detail(format_args!(
            "{}: downloaded {file_name}, {mb:.1} MB in {} ({mb_per_s:.1} MB/s)",
            request.app,
            output::duration(took)
        ));
    }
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

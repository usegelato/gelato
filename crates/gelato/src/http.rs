//! HTTP downloads, with Scoop's request conventions (user agent, referer, `SourceForge` links).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::RANGE;

use crate::config::Config;
use crate::hash::Hasher;
use crate::manifest::HashAlgorithm;

pub struct Http {
    client: Client,
    github_token: Option<String>,
}

impl Http {
    pub fn new(config: &Config) -> Result<Self> {
        let mut builder = Client::builder()
            .user_agent(user_agent())
            .connect_timeout(Duration::from_secs(30))
            .tcp_keepalive(Duration::from_secs(15))
            .tcp_keepalive_interval(Duration::from_secs(5))
            .tcp_keepalive_retries(3);
        match config.get_str("proxy") {
            Some("none") => builder = builder.no_proxy(),
            Some(proxy) if proxy != "default" => builder = builder.proxy(scoop_proxy(proxy)?),
            _ => {}
        }
        let github_token = std::env::var("SCOOP_GH_TOKEN")
            .or_else(|_| std::env::var("GITHUB_TOKEN"))
            .ok()
            .or_else(|| config.get_str("gh_token").map(str::to_owned))
            .filter(|t| !t.is_empty());
        Ok(Self {
            client: builder.build()?,
            github_token,
        })
    }

    pub fn get_text(&self, url: &str) -> Result<String> {
        let response = self
            .request(url, &BTreeMap::new())
            .timeout(Duration::from_secs(30))
            .send()?
            .error_for_status()?;
        Ok(response.text()?)
    }

    pub fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        Ok(serde_json::from_str(&self.get_text(url)?)?)
    }

    /// Downloads `url` to `dest`, returning the digest of the bytes written.
    /// `progress` is called with the total size (once known) and the bytes so far.
    ///
    /// Transient failures (a dropped connection, a timeout, a 5xx answer) are retried, resuming
    /// where the last attempt stopped if the server supports ranges; the caller's hash check
    /// covers the whole file either way.
    pub fn download(
        &self,
        url: &str,
        dest: &Path,
        cookies: &BTreeMap<String, String>,
        algorithm: HashAlgorithm,
        mut progress: impl FnMut(Option<u64>, u64),
    ) -> Result<String> {
        let file =
            File::create(dest).with_context(|| format!("can't create {}", dest.display()))?;
        let mut partial = Partial {
            file,
            hasher: Hasher::new(algorithm),
            algorithm,
            written: 0,
        };
        let mut delay = RETRY_DELAY;
        for attempt in 1.. {
            match self.download_attempt(url, cookies, &mut partial, &mut progress) {
                Ok(()) => break,
                Err(failure) if failure.transient && attempt < ATTEMPTS => {
                    crate::output::warn(format!(
                        "{:#}; retrying ({}/{})",
                        failure.error,
                        attempt + 1,
                        ATTEMPTS
                    ));
                    std::thread::sleep(delay);
                    delay *= 2;
                }
                Err(failure) => return Err(failure.error),
            }
        }
        Ok(partial.hasher.finish())
    }

    /// One request for the rest of `partial`.
    fn download_attempt(
        &self,
        url: &str,
        cookies: &BTreeMap<String, String>,
        partial: &mut Partial,
        progress: &mut dyn FnMut(Option<u64>, u64),
    ) -> Result<(), Failure> {
        let mut request = self.request(url, cookies);
        if partial.written > 0 {
            request = request.header(RANGE, format!("bytes={}-", partial.written));
        }
        let mut response = request
            .send()
            .with_context(|| format!("can't download {url}"))
            .map_err(Failure::transient)?;
        let status = response.status();
        if status == StatusCode::RANGE_NOT_SATISFIABLE && partial.written > 0 {
            partial.restart().map_err(Failure::permanent)?;
            return Err(Failure::transient(anyhow!(
                "can't resume {url}: {status}; restarting download"
            )));
        }
        if !status.is_success() {
            let retry = status.is_server_error()
                || [StatusCode::REQUEST_TIMEOUT, StatusCode::TOO_MANY_REQUESTS].contains(&status);
            return Err(Failure {
                error: anyhow!("can't download {url}: {status}"),
                transient: retry,
            });
        }
        if partial.written > 0 && status != StatusCode::PARTIAL_CONTENT {
            // The server ignored the range: start over.
            partial.restart().map_err(Failure::permanent)?;
        }
        let total = response.content_length().map(|len| partial.written + len);
        let mut buf = vec![0; 1 << 16];
        loop {
            let n = response
                .read(&mut buf)
                .with_context(|| format!("download of {url} failed"))
                .map_err(Failure::transient)?;
            if n == 0 {
                return Ok(());
            }
            partial
                .file
                .write_all(&buf[..n])
                .context("can't write the download")
                .map_err(Failure::permanent)?;
            partial.hasher.update(&buf[..n]);
            partial.written += n as u64;
            progress(total, partial.written);
        }
    }

    fn request(&self, url: &str, cookies: &BTreeMap<String, String>) -> RequestBuilder {
        let url = request_url(url);
        let mut request = self.client.get(&url);
        if !url.contains("sourceforge.net")
            && !url.contains("portableapps.com")
            && let Some((base, _)) = url.rsplit_once('/')
        {
            request = request.header("Referer", format!("{base}/"));
        }
        if let Some(token) = &self.github_token
            && url.starts_with("https://api.github.com/")
        {
            request = request.bearer_auth(token);
        }
        if !cookies.is_empty() {
            let header: Vec<_> = cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
            request = request.header("Cookie", header.join("; "));
        }
        request
    }
}

/// Attempts per download, the first included.
const ATTEMPTS: u32 = 4;
/// The wait before the first retry; it doubles for each one after.
const RETRY_DELAY: Duration = Duration::from_millis(500);

/// A download in progress: the bytes so far are in the file and the hasher.
struct Partial {
    file: File,
    hasher: Hasher,
    algorithm: HashAlgorithm,
    written: u64,
}

impl Partial {
    fn restart(&mut self) -> Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.hasher = Hasher::new(self.algorithm);
        self.written = 0;
        Ok(())
    }
}

/// Why a download attempt failed, and whether trying again may help.
struct Failure {
    error: anyhow::Error,
    transient: bool,
}

impl Failure {
    fn transient(error: anyhow::Error) -> Self {
        Self {
            error,
            transient: true,
        }
    }

    fn permanent(error: anyhow::Error) -> Self {
        Self {
            error,
            transient: false,
        }
    }
}

/// The URL to request: without the `#/rename` fragment, `SourceForge` links reshaped to skip
/// redirects (as Scoop does).
fn request_url(url: &str) -> String {
    static SOURCEFORGE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?:downloads\.)?sourceforge\.net/projects?/(?<project>[^/]+)/(?:files/)?(?<file>.*?)(?:$|/download|\?)",
        )
        .expect("valid regex")
    });
    let url = url.split('#').next().unwrap_or(url);
    match SOURCEFORGE.captures(url) {
        Some(c) => format!(
            "https://downloads.sourceforge.net/project/{}/{}",
            &c["project"], &c["file"]
        ),
        None => url.to_owned(),
    }
}

/// Scoop's `proxy` config: `[user:password@]host:port`.
fn scoop_proxy(proxy: &str) -> Result<reqwest::Proxy> {
    let (credentials, address) = match proxy.rsplit_once('@') {
        Some((credentials, address)) => (Some(credentials), address),
        None => (None, proxy),
    };
    let mut result = reqwest::Proxy::all(format!("http://{address}"))?;
    if let Some((user, password)) = credentials.and_then(|c| c.split_once(':'))
        && user != "currentuser"
    {
        result = result.basic_auth(user, password);
    }
    Ok(result)
}

fn user_agent() -> String {
    let arch = if std::env::var_os("ProgramFiles(Arm)").is_some() {
        "ARM64"
    } else {
        "Win64; x64"
    };
    format!(
        "Scoop/1.0 (+http://scoop.sh/) gelato/{} (Windows NT 10.0; {arch})",
        env!("CARGO_PKG_VERSION")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reshapes_request_urls() {
        assert_eq!(request_url("https://x/a.exe#/dl.7z"), "https://x/a.exe");
        assert_eq!(
            request_url(
                "https://sourceforge.net/projects/winscp/files/WinSCP/6.3/WinSCP-6.3.zip/download"
            ),
            "https://downloads.sourceforge.net/project/winscp/WinSCP/6.3/WinSCP-6.3.zip"
        );
    }
}

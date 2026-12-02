//! HTTP downloads, with Scoop's request conventions (user agent, referer, `SourceForge` links).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client, RequestBuilder};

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
            .connect_timeout(Duration::from_secs(30));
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
            .send()?
            .error_for_status()?;
        Ok(response.text()?)
    }

    pub fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        Ok(serde_json::from_str(&self.get_text(url)?)?)
    }

    /// Downloads `url` to `dest`, returning the digest of the bytes written.
    /// `progress` is called with the total size (once known) and the bytes so far.
    pub fn download(
        &self,
        url: &str,
        dest: &Path,
        cookies: &BTreeMap<String, String>,
        algorithm: HashAlgorithm,
        mut progress: impl FnMut(Option<u64>, u64),
    ) -> Result<String> {
        let mut response = self
            .request(url, cookies)
            .send()
            .with_context(|| format!("can't download {url}"))?;
        if !response.status().is_success() {
            bail!("can't download {url}: {}", response.status());
        }
        let total = response.content_length();
        let mut file =
            File::create(dest).with_context(|| format!("can't create {}", dest.display()))?;
        let mut hasher = Hasher::new(algorithm);
        let mut buf = vec![0; 1 << 16];
        let mut written = 0;
        loop {
            let n = response
                .read(&mut buf)
                .with_context(|| format!("download of {url} failed"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            written += n as u64;
            progress(total, written);
        }
        file.sync_all()?;
        Ok(hasher.finish())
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

/// The URL to request: without the `#/rename` fragment, `SourceForge` links reshaped to skip
/// redirects (as Scoop does).
fn request_url(url: &str) -> String {
    let url = url.split('#').next().unwrap_or(url);
    let sourceforge = regex::Regex::new(
        r"(?:downloads\.)?sourceforge\.net/projects?/(?<project>[^/]+)/(?:files/)?(?<file>.*?)(?:$|/download|\?)",
    )
    .expect("valid regex");
    match sourceforge.captures(url) {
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

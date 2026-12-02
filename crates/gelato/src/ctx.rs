//! What every command needs: config, layout and (lazily) an HTTP client.

use std::cell::OnceCell;

use anyhow::Result;

use crate::bucket::Bucket;
use crate::config::Config;
use crate::http::Http;
use crate::layout::Layout;
use crate::manifest::Arch;

pub struct Ctx {
    pub config: Config,
    pub layout: Layout,
    http: OnceCell<Http>,
}

impl Ctx {
    pub fn new() -> Result<Self> {
        let config = Config::load()?;
        let layout = Layout::new(&config)?;
        Ok(Self {
            config,
            layout,
            http: OnceCell::new(),
        })
    }

    pub fn http(&self) -> Result<&Http> {
        if let Some(http) = self.http.get() {
            return Ok(http);
        }
        let http = Http::new(&self.config)?;
        Ok(self.http.get_or_init(|| http))
    }

    /// Whether scripts from `bucket` run without asking: Scoop's known buckets (by remote URL)
    /// and the buckets named in the `trusted_buckets` config.
    #[must_use]
    pub fn trusts(&self, bucket: &Bucket) -> bool {
        bucket.is_known()
            || self
                .config
                .get_list("trusted_buckets")
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&bucket.name))
    }

    /// `--arch`, else the `default_architecture` config, else the machine's.
    pub fn arch(&self, requested: Option<Arch>) -> Result<Arch> {
        if let Some(arch) = requested {
            return Ok(arch);
        }
        match self.config.get_str("default_architecture") {
            Some(configured) => Arch::parse(configured),
            None => Ok(Arch::system()),
        }
    }
}

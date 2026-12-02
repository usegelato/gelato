//! Where things live under the Scoop root.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::{Config, home_dir};

/// Directory names inside `apps\<app>` that belong to gelato's update transaction.
pub const STAGING: &str = ".new";
pub const BACKUP: &str = ".old";

#[derive(Debug, Clone)]
pub struct Layout {
    pub root: PathBuf,
    pub cache: PathBuf,
}

impl Layout {
    /// The root is `$env:SCOOP`, else the `root_path` config, else `~\scoop`; the cache is
    /// `$env:SCOOP_CACHE`, else `cache_path`, else `<root>\cache`.
    pub fn new(config: &Config) -> Result<Self> {
        let root = match (std::env::var_os("SCOOP"), config.get_str("root_path")) {
            (Some(dir), _) => PathBuf::from(dir),
            (None, Some(dir)) => PathBuf::from(dir),
            (None, None) => home_dir()?.join("scoop"),
        };
        let cache = match (
            std::env::var_os("SCOOP_CACHE"),
            config.get_str("cache_path"),
        ) {
            (Some(dir), _) => PathBuf::from(dir),
            (None, Some(dir)) => PathBuf::from(dir),
            (None, None) => root.join("cache"),
        };
        Ok(Self { root, cache })
    }

    #[must_use]
    pub fn apps(&self) -> PathBuf {
        self.root.join("apps")
    }

    #[must_use]
    pub fn app(&self, app: &str) -> PathBuf {
        self.apps().join(app)
    }

    /// The installed version's directory: a stable path that survives updates.
    #[must_use]
    pub fn current(&self, app: &str) -> PathBuf {
        self.app(app).join("current")
    }

    #[must_use]
    pub fn shims(&self) -> PathBuf {
        self.root.join("shims")
    }

    #[must_use]
    pub fn persist(&self, app: &str) -> PathBuf {
        self.root.join("persist").join(app)
    }

    #[must_use]
    pub fn buckets(&self) -> PathBuf {
        self.root.join("buckets")
    }

    #[must_use]
    pub fn modules(&self) -> PathBuf {
        self.root.join("modules")
    }

    /// Takes the root's lock, waiting if another gelato process holds it.
    pub fn lock(&self) -> Result<File> {
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("can't create {}", self.root.display()))?;
        let file = File::create(self.root.join(".gelato.lock"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                crate::output::warn("waiting for another gelato process to finish");
                file.lock()?;
            }
            Err(TryLockError::Error(err)) => return Err(err).context("can't lock the Scoop root"),
        }
        Ok(file)
    }

    /// Shortens paths under the home directory to `~\...` for display.
    #[must_use]
    pub fn friendly(path: &Path) -> String {
        match home_dir()
            .ok()
            .and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf))
        {
            Some(rest) => format!("~\\{}", rest.display()),
            None => path.display().to_string(),
        }
    }
}

//! Command-line interface: Scoop's commands and flags, so existing habits and scripts carry over.
//!
//! Deliberate gaps against Scoop: no `--global` (out of scope for v1), no `alias` (Scoop aliases
//! are PowerShell snippets), no `create` / `virustotal`. Scoop's per-command `-q` and `info -v`
//! are the global `--quiet` / `--verbose` here.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::manifest::Arch;

#[derive(Debug, Parser)]
#[command(name = "gelato", version, about, propagate_version = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Use quiet output
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub quiet: bool,

    /// Use verbose output (full paths and URLs)
    #[arg(short, long, global = true)]
    pub verbose: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Manage buckets
    #[command(subcommand)]
    Bucket(BucketCommand),

    /// Show or clear the download cache
    Cache {
        #[command(subcommand)]
        command: Option<CacheCommand>,
    },

    /// Show the manifest of an app
    Cat { app: String },

    /// Check for potential problems
    Checkup,

    /// Remove old versions (left by Scoop or an interrupted install) and outdated downloads
    Cleanup {
        apps: Vec<String>,
        /// Clean up all apps (alternative to '*')
        #[arg(short, long)]
        all: bool,
        /// Remove outdated download cache
        #[arg(short = 'k', long)]
        cache: bool,
    },

    /// Generate shell tab-completion scripts
    Completions {
        /// Target shell (powershell, bash, zsh, fish, elvish)
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },

    /// Get or set configuration values: `config`, `config <name> [<value>]`, `config rm <name>`
    Config {
        name: Option<String>,
        value: Option<String>,
    },

    /// List the dependencies of an app, in installation order
    Depends { app: String },

    /// Download apps into the cache without installing them
    Download {
        #[arg(required = true)]
        apps: Vec<String>,
        /// Force download (overwrite cache)
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        fetch: FetchArgs,
    },

    /// Export installed apps, buckets and holds as JSON (scoopfile)
    Export {
        /// Export the configuration file too
        #[arg(short, long)]
        config: bool,
    },

    /// Hold apps to prevent them from being updated
    Hold {
        #[arg(required = true)]
        apps: Vec<String>,
    },

    /// Open an app's homepage
    Home { app: String },

    /// Install apps, buckets and holds from a scoopfile
    Import { file: String },

    /// Show information about an app
    Info {
        app: String,
        #[command(flatten)]
        json: JsonArg,
    },

    /// Install apps
    Install {
        #[arg(required = true)]
        apps: Vec<String>,
        /// Don't install dependencies automatically
        #[arg(short, long)]
        independent: bool,
        #[command(flatten)]
        fetch: FetchArgs,
    },

    /// List installed apps
    List {
        query: Option<String>,
        #[command(flatten)]
        json: JsonArg,
    },

    /// Show the install path of an app
    Prefix { app: String },

    /// Recreate an app's shims, shortcuts and environment
    Reset {
        #[arg(required = true)]
        apps: Vec<String>,
    },

    /// Go back to the version an app had before its last update, and hold it there
    Rollback {
        #[arg(required = true)]
        apps: Vec<String>,
    },

    /// Search available apps
    Search {
        query: Option<String>,
        #[command(flatten)]
        json: JsonArg,
    },

    /// Set up gelato from the folder it was unpacked to (run by the installer)
    #[command(hide = true)]
    Setup,

    /// Unpack an MSI into a folder as `msiexec /a` would (for manifest scripts)
    #[command(hide = true)]
    ExpandMsi {
        msi: std::path::PathBuf,
        target: std::path::PathBuf,
    },

    /// Manage shims
    #[command(subcommand)]
    Shim(ShimCommand),

    /// Show apps with available updates
    Status {
        /// Only check installed apps; don't fetch buckets or check for a gelato update
        #[arg(short, long)]
        local: bool,
        #[command(flatten)]
        json: JsonArg,
    },

    /// Allow held apps to be updated again
    Unhold {
        #[arg(required = true)]
        apps: Vec<String>,
    },

    /// Uninstall apps
    Uninstall {
        #[arg(required = true)]
        apps: Vec<String>,
        /// Remove persistent data and leftover user-data folders too
        #[arg(short, long)]
        purge: bool,
        /// Remove leftover user-data folders without asking (with --purge)
        #[arg(short, long)]
        yes: bool,
    },

    /// Update apps; without arguments, update gelato and the buckets
    Update {
        apps: Vec<String>,
        /// Update all apps (alternative to '*')
        #[arg(short, long)]
        all: bool,
        /// Update even when there isn't a newer version
        #[arg(short, long)]
        force: bool,
        /// Don't install dependencies automatically
        #[arg(short, long)]
        independent: bool,
        /// Don't use the download cache
        #[arg(short = 'k', long)]
        no_cache: bool,
        /// Skip hash validation (use with caution!)
        #[arg(short, long = "skip-hash-check")]
        skip_hash_check: bool,
        /// Run by the `auto_update` task: refresh first, never ask anything
        #[arg(long, hide = true)]
        scheduled: bool,
    },

    /// Show the path of a command
    Which {
        command: String,
        #[command(flatten)]
        json: JsonArg,
    },
}

/// `--json`, for commands whose output scripts may want to read.
#[derive(Debug, Args, Clone, Copy)]
pub struct JsonArg {
    /// Print JSON instead of a table, for scripts
    #[arg(long)]
    pub json: bool,
}

/// Options shared by commands that fetch and verify app archives.
#[derive(Debug, Args)]
pub struct FetchArgs {
    /// Don't use the download cache
    #[arg(short = 'k', long)]
    pub no_cache: bool,
    /// Skip hash validation (use with caution!)
    #[arg(short, long = "skip-hash-check")]
    pub skip_hash_check: bool,
    /// Don't update gelato first if it's outdated
    #[arg(short = 'u', long, alias = "no-update-scoop")]
    pub no_self_update: bool,
    /// Use the given architecture, if the app supports it
    #[arg(short, long, value_enum)]
    pub arch: Option<Arch>,
}

#[derive(Debug, Subcommand)]
pub enum BucketCommand {
    /// Add a bucket; known buckets need no repository URL
    Add { name: String, repo: Option<String> },
    /// List added buckets
    List,
    /// List known buckets
    Known,
    /// Remove a bucket
    Rm { name: String },
}

#[derive(Debug, Subcommand)]
pub enum CacheCommand {
    /// Show cached downloads (default)
    Show { apps: Vec<String> },
    /// Remove cached downloads; '*' removes all
    Rm {
        #[arg(required = true)]
        apps: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ShimCommand {
    /// Add a shim for a command
    Add {
        name: String,
        path: PathBuf,
        /// Arguments the shim always passes
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Remove shims
    Rm {
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// List shims, optionally filtered by regex patterns
    List { patterns: Vec<String> },
    /// Show information about a shim
    Info { name: String },
    /// Switch a shim to another app that provides the same command
    Alter { name: String },
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn accepts_scoop_spellings() {
        let cli = Cli::try_parse_from([
            "gelato",
            "install",
            "git",
            "-a",
            "arm64",
            "--no-update-scoop",
        ])
        .unwrap();
        let Command::Install { fetch, .. } = cli.command else {
            panic!("expected install");
        };
        assert_eq!(fetch.arch, Some(Arch::Arm64));
        assert!(fetch.no_self_update);
    }

    #[test]
    fn info_verbose_is_global() {
        let cli = Cli::try_parse_from(["gelato", "info", "git", "-v"]).unwrap();
        assert!(cli.verbose);
    }
}

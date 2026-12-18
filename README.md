# Gelato 🍨

Gelato is a package manager for Windows that works with [Scoop](https://scoop.sh)'s buckets
and commands. It stands on its own: you don't need Scoop (or Git) installed to use it. If you
already use Scoop, you can switch without reinstalling anything: `gelato install`,
`gelato update *` and the rest do what you're used to, just faster.

It also fixes a few things that bug Scoop users:

- An update replaces the app in place. The app's folder never changes, so pinned taskbar
  icons and shortcuts keep working, and there are no old versions to clean up.
- Uninstalling removes everything the app added: shims, shortcuts, PATH entries, environment
  variables, cached downloads and the dependencies it brought along that nothing else needs.
  Your settings in `persist` stay unless you pass `--purge`.
- Every download is checked against the hash in its manifest. Apps from buckets outside
  Scoop's known list show you their install scripts and ask before running them.
- No telemetry. Gelato only contacts your buckets, the download addresses in manifests, and
  GitHub's API: for its own updates, to find apps in known buckets you haven't added, and to
  see how old a manifest is when a download fails its hash check.

## Install

```powershell
irm https://raw.githubusercontent.com/usegelato/gelato/main/install.ps1 | iex
```

This installs Gelato into your Scoop folder (`~\scoop`, or `$env:SCOOP` if you've set it),
puts its `shims` folder on your PATH and adds the main bucket. Without Scoop, it creates that
folder and Gelato manages it alone. You don't need admin rights.

Every release zip and exe carries a build provenance attestation. To check that a file was
built by this repository's release workflow:

```powershell
gh attestation verify ~\scoop\apps\gelato\current\gelato.exe --repo usegelato/gelato
```

## Coming from Scoop

Gelato uses your existing Scoop folder, buckets and config. Apps you installed with Scoop keep
working; Gelato moves each one to its own layout the next time it updates it. To do them all
at once, run `gelato cleanup *`.

## Usage

```powershell
gelato bucket add extras          # add a bucket
gelato search ripgrep             # find an app
gelato install git ripgrep        # install apps (and what they depend on)
gelato update                     # update Gelato and your buckets
gelato update *                   # update all apps
gelato hold git                   # keep git at its current version
gelato rollback git               # go back to the version before the last update (and hold it)
gelato status                     # see what's outdated, with links to the release notes
gelato status --json              # list, info, search and which also print JSON, for scripts
gelato uninstall ripgrep --purge  # remove an app and its settings
gelato export > apps.json         # save your setup...
gelato import apps.json           # ...and restore it on another machine
gelato completions powershell     # generate shell tab completions
```

Run `gelato help` or `gelato <command> --help` for the full list. Not supported yet:
`--global` installs, `alias`, `create`, `virustotal` and installing a specific version
(`app@version`).

## Performance

![Gelato 0.7.2 vs Scoop 0.6.0. Gelato lists installed apps in 23 ms, installs six apps in 11.7 s and updates four apps in 13.5 s.](docs/performance.png)

Median times from the [December 18, 2026 benchmark run](https://github.com/usegelato/gelato/actions/runs/50298392932)
on a GitHub-hosted Windows runner.

## Configuration

Gelato reads Scoop's config file, `~\.config\scoop\config.json`. Change it with
`gelato config <name> <value>`; Gelato uses `root_path`, `cache_path`, `proxy`, `gh_token`
and `default_architecture`. The `SCOOP`, `SCOOP_CACHE` and `SCOOP_GH_TOKEN` (or
`GITHUB_TOKEN`) environment variables work as they do in Scoop.

These settings are Gelato's own:

```powershell
# Update your apps in the background, daily or weekly (a Scheduled Task; no admin rights).
# Held apps stay as they are. `off` removes the task.
gelato config auto_update daily
# Before `install`, Gelato updates itself and the buckets if that was over 3 hours ago.
# Change the hours, or turn it off (`gelato update` still does it by hand).
gelato config auto_refresh false
# Run install scripts from these buckets without asking (as for Scoop's own buckets)
gelato config trusted_buckets my-bucket,work
# Update Gelato from a fork or mirror (a GitHub "latest release" API URL)
gelato config self_update_url https://api.github.com/repos/me/gelato/releases/latest
```

## Building from source

You need Rust (see `rust-version` in `Cargo.toml`), [just](https://just.systems),
[prek](https://prek.j178.dev) and [cargo-deny](https://github.com/EmbarkStudios/cargo-deny).

```powershell
just hooks     # install the git hooks
just check     # format check, clippy, cargo deny, tests
just release   # local optimized build in target\release
just dist      # the release zip, built as CI builds it, in target\artifacts
```

`cargo test -- --ignored` also parses every manifest in your local Scoop buckets and runs the
PowerShell helpers that manifest scripts use.

Read [docs/CONTRIBUTE.md](docs/CONTRIBUTE.md) before sending changes, and
[docs/DESIGN.md](docs/DESIGN.md) for how Gelato works inside. Report security issues
privately, as [docs/SECURITY.md](docs/SECURITY.md) describes.

## License

[MIT](LICENSE)

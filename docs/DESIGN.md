# Design

Gelato is a drop-in replacement for [Scoop](https://scoop.sh): same buckets, same commands,
same root (`$env:SCOOP`, the `root_path` config, or `~\scoop`) and config file, written in Rust.

## Layout

```
~\scoop\
  apps\<app>\current\       real directory, the only version installed
    scoop-manifest.json     the manifest it was installed from
    scoop-install.json      bucket or URL, architecture, hold, approved script digest
    gelato-previous.json    manifest and receipt of the version the last update replaced
  buckets\<name>\           git repositories (gelato's are bare and shallow)
  cache\                    downloads, named as Scoop names them: <app>#<version>#<url hash><ext>
  persist\<app>\            data kept across updates
  shims\                    on PATH
```

`current` is a real directory, not Scoop's junction to `apps\<app>\<version>`. Its path never
changes, so taskbar pins and shortcuts survive updates (a pin records the resolved exe path,
which under Scoop is the versioned one), and no old versions pile up. Scoop's `manifest.json`
/ `install.json` are read too, so apps Scoop installed work unchanged.

## Install and update transaction

```
download all + verify hashes → extract into apps\<app>\.new
→ (update) refuse if a program from the app runs or current can't move;
  pre_uninstall, uninstaller, unlink, post_uninstall
→ rename current → .old, .new → current
→ pre_install, installer, persist, shims, shortcuts, psmodule, env, post_install
→ write receipts → delete everything in apps\<app> but current → prune the app's cache
```

An update records the version it replaced in `gelato-previous.json`, and its downloads stay in
the cache (`cleanup --cache` keeps them too). `rollback` installs that version through the same
transaction, from the cache when the files are there, and holds the app so `update *` doesn't
undo it. That covers what `app@version` is mostly wanted for without keeping version folders;
a second `rollback` goes forward again.

Each app is its own transaction: when one fails (planning, download, install), the others
still go ahead, and the command fails at the end.

The renames retry for up to 1.5 s while a file is in use: virus scanners and the search indexer
briefly open new files, and Windows won't move a folder with an open file. If `.new` can't
become `current`, `.old` goes back and is relinked, as after any failure before the swap. A
failure after the swap removes the new version, renames `.old` back and relinks it. A crash
mid-swap is repaired on the next run (`.old` without `current` is restored). Scripts always see
`$dir` = `current`, the path the app keeps. A lock file in the root stops two gelato processes
from working at once.

Apps Scoop installed are migrated on their next `update` or by `cleanup`: the `current`
junction becomes the real directory and old version folders go.

## Uninstall

Shims, shortcuts, environment variables, PATH entries, persist links and modules are derived
from the installed copy of the manifest, which never changes after install; that works the
same for apps Scoop installed. A shim is removed only if it still points into the app; when
the app that owned a command is uninstalled, another installed app that provides it takes the
command over (as in Scoop; `gelato shim alter` switches by hand).
`--purge` also removes `persist\<app>`. The app's downloads leave the cache too.

Persisted files are hard links and persisted folders junctions, as in Scoop. An app that saves
by writing a new file and renaming it over the old one breaks the hard link: its changes then
live only in the app's folder, and Scoop loses them with the next update. Before unlinking (on
update, uninstall and `reset`), gelato compares each file with its persisted copy by file ID;
a copy that is no longer linked is saved to `persist` if it is the newer one, and so are the
files in a folder the app put where the junction was. `checkup` lists such paths.

The receipt marks apps installed only as dependencies (`"dependency": true`; asking for one
by name with `install` clears it). Uninstalling warns when apps that stay need one of the apps
going, and then also uninstalls the dependencies the removed apps were the last to need, and
in turn theirs. `cleanup *` removes any other dependency nothing needs, such as one an update
dropped. Apps Scoop installed carry no mark and are never removed this way.

An uninstall is all or nothing: before any uninstall step runs, `apps\<app>` is renamed into
a trash folder and back, so a file in use stops it while everything is intact. Afterwards the
folder leaves in one rename to `apps\.gelato-trash-*` and is deleted from there.

## Safety

- **Hashes are mandatory.** A download without one is refused unless `--skip-hash-check` is
  given. The hash, not the transport, is the integrity guarantee, so plain `http` URLs are
  allowed (127 in the surveyed buckets). A mismatch comes with a hint: gelato fetches the app's
  bucket and either says it has a fixed manifest now (run the command again) or that the file
  was replaced upstream, with when the manifest last changed and where to report it (GitHub's
  API, for buckets on GitHub).
- **Paths are confined.** Archive entries with absolute paths or `..` are refused, links in
  archives are skipped, and shim, shortcut and persist names and `extract_dir`/`extract_to`
  can't leave the app's directory.
- **Manifest scripts** run in a separate `pwsh` (or Windows PowerShell)
  `-NoProfile -NonInteractive`, with Scoop's variables and a prelude of the Scoop helpers
  scripts call (`crates/gelato/src/prelude.ps1`). Scripts from
  [known buckets](https://github.com/ScoopInstaller/Scoop/blob/master/buckets.json) (matched by
  remote URL) and from buckets listed in the `trusted_buckets` config run as they are; others
  are shown and need a `y` on a terminal. The approval is stored as a digest, so a changed
  script asks again.
- **No elevation**, user-scope environment only. `--global` is out of scope for v1.
- **No silent bucket switch:** an installed app updates from the bucket it came from. A name in
  two buckets warns and takes the first (known buckets first); write `bucket/app` to choose.
  An app in none of the added buckets is looked up in the known buckets that aren't added, and
  the error names the bucket to add (`search` lists such apps too, as Scoop's does). Each
  bucket's file list comes from GitHub's tree API and is cached for a day in
  `cache\gelato-known-buckets.json`; nothing is ever added or installed from there unasked.
- `unsafe` is denied workspace-wide and allowed only in `gelato::sys` and the shim's three
  Win32 functions.

## Speed

- No PowerShell for gelato's own work, only for manifest scripts.
- Buckets are cloned and fetched with `gix` (no `git.exe`), all in parallel; manifests are read
  from the fetched commit, so no worktree is needed. A bare clone gets its `scripts\` folder
  written out, because manifests read helper files from `$bucketsdir\<bucket>\scripts`. Bare
  shallow buckets automatically compact back to one packfile once repeated fetches accumulate
  more than 20 packs.
- `search` scans buckets in parallel across threads straight from git objects, pre-filtering
  raw blob bytes before parsing JSON.
- Downloads run in parallel and are hashed while they stream, with TCP keepalive probes to
  detect stalled connections. A dropped connection, a timeout, a 416 range mismatch or a
  5xx/408/429 answer is retried up to three times (0.5 s, 1 s, 2 s apart), resuming with a
  `Range` request where the server allows it.
- zip, 7z (also self-extracting `.7z.exe`), tar.*, single compressed files and standard MSIs
  (with embedded CAB streams) are extracted natively, filtering `extract_dir` inline. Non-standard
  MSIs fall back to `msiexec /a`, Inno Setup uses `innounp`, and everything else (NSIS, rar,
  iso, …) uses 7-Zip; these helpers are installed on demand, as Scoop does.
  Manifests rename downloads to `#/dl.7z` to make Scoop use 7-Zip whatever they hold (1,145
  URLs, mostly installers), so a `.7z` is extracted by its content: a zip natively, a 7z or
  self-extracting 7z natively, anything else with 7-Zip, which such a download brings along
  unless its URL names a native format.

## Architecture

On ARM64, gelato picks `arm64` (if the manifest has it), then `64bit` (emulated), then `32bit`;
on x64, `64bit` then `32bit`. `--arch` and the `default_architecture` config override. An
update keeps the architecture an app was installed with.

## Shims

Scoop's formats, so Scoop and gelato can share a root: `<name>.exe` + `<name>.shim` for
programs (a copy of the pre-built `gelato-shim.exe`, or `gelato-shim-gui.exe` for GUI programs
so no console window flashes and build attestations / code signatures stay intact), `.cmd` and
an extensionless sh script for batch, PowerShell, jar and Python targets.

The launcher puts the program in a job object that ends it when the launcher ends, as Scoop's
shim does: killing a shim (an editor stopping a language server, a CI timeout) doesn't leave
the program running. Processes the program starts break away from the job, so background
servers it launches live on.

## CLI

Scoop's commands and flags, so habits and scripts carry over. Not in v1: `--global`, `alias`
(Scoop aliases are PowerShell snippets), `create`, `virustotal`, `app@version`. Scoop's
per-command `-q` and `info -v` are global `--quiet` / `--verbose`; `--no-update-scoop` is
accepted as an alias of `--no-self-update`. `setup` (hidden) installs gelato itself.

Output follows uv:

- stdout carries only data (`list`, `search`, `which`, `prefix`, `cat`, `export`, …), so it
  pipes cleanly; everything else, script output included, goes to stderr.
- One summary line per phase with timing: `Updated 4 buckets in 0.8s`,
  `Installed 2 apps in 3.1s`, followed by the changes: ` + git 2.47.1`,
  ` ~ 7zip 24.08 -> 24.09`, ` - foo 1.0`.
- Progress bars only on a terminal; `error:` / `warning:` prefixes with `Caused by:` chains.

## Self-update and releases

`gelato update` without arguments updates gelato and the buckets; `install` does the same
first when the last update is over 3 hours old, as Scoop does (`auto_refresh` sets the hours or
turns it off).

`gelato config auto_update daily` (or `weekly`) registers a per-user Scheduled Task, created
from an XML definition with `schtasks` (no elevation): at noon, or at the next logon when that
was missed, it runs `update --all --scheduled`, which refreshes first whatever `auto_refresh`
says, never asks (scripts that need approval fail for that app), and writes a size-capped audit
log to `apps\gelato\auto-update.log` (surfaced by `gelato checkup` on error). The task starts
`apps\gelato\auto-update.exe`, a copy of `gelato-shim-gui.exe` pointing at `gelato.exe`; the
GUI launcher starts its target with `CREATE_NO_WINDOW`, so no console window opens. It lives
outside `shims`, and is refreshed alongside shims on self-update. `off` deletes the task,
launcher and log. Gelato updates itself from the
[usegelato/gelato](https://github.com/usegelato/gelato) GitHub releases, verifying the asset's
SHA-256 digest from the release API (no release yet is not an error). The running exe is
renamed aside (Windows allows that) and replaced; the leftover is removed on the next run.
`gelato.exe`, `gelato-shim.exe` and `gelato-shim-gui.exe` are replaced together or not at all:
all three are copied next to their targets first, and a failed rename puts the old files back.
Program shims are copies of the launchers, so they are rewritten with the new ones (a running
shim is renamed aside first).

A merge to `main` that raises the crate version makes CI run its checks on the commit, then
build both targets with the `dist` profile (fat LTO, one codegen unit, `panic = "abort"`) via
`just dist <target>` and publish `gelato-<target>.zip` (`gelato.exe`, `gelato-shim.exe`,
`gelato-shim-gui.exe`).
The zips and both exes get a build provenance attestation (`gh attestation verify`). Gelato
itself checks only the digest: verifying Sigstore bundles would add a large dependency, and
the attestation's value is that anyone can check a binary independently of GitHub's release
page.

## Testing

`just test` runs three kinds of tests; `just coverage` measures them. CI fails when line
coverage is below 80 % in total or in any single file, so a well-covered total can't hide an
untested module.

- **Unit and property tests** next to the code. Property tests (proptest) cover rules that
  must hold for every input: paths from archives and manifests never leave their directory,
  cache names round-trip, the shim forwards its command line untouched, version ordering.
- **End-to-end tests** (`crates/gelato/tests/`) run the real `gelato.exe` against a scratch
  root, config, Start menu and registry key, with downloads from a local HTTP server
  (`tests/common`). They cover install/update/uninstall, rollback, interrupted swaps, Scoop
  migration, scripts and installers, buckets (local git repositories), self-update and the
  failure paths (bad hashes, files in use, running apps). Nothing reaches the network.
- **Launcher tests** (`crates/shim/tests/`) run `gelato-shim.exe` as a shim.

Everything gelato writes can be redirected, which the end-to-end tests use:

| Variable | Redirects |
|---|---|
| `SCOOP`, `SCOOP_CACHE` | root and cache |
| `XDG_CONFIG_HOME` | the config file |
| `APPDATA` | Start menu shortcuts |
| `GELATO_TEST_ENV_KEY` | user environment: `HKCU\<key>` instead of `HKCU\Environment` |
| `GELATO_TEST_GITHUB_API` | GitHub's API (known-bucket listings) |
| `GELATO_TEST_SCHTASKS` | the program run instead of `schtasks.exe` |

## Bucket survey

Decisions above are based on the main, extras, java and nonportable buckets (2026-12, 4,684
manifests):

| What | Count |
|---|---|
| Manifests with any script | 1,502 (main 16 %, extras 42 %) |
| `installer.script` / `uninstaller.script` | 391 / 263 |
| Missing hash | 7 (all nonportable) |
| `architecture` blocks | 3,646 |
| URLs: zip / exe / 7z / msi / tar.* / nupkg / other | 4,041 / 1,177 / 864 / 273 / 387 / 74 / ~250 |
| `innosetup: true` | 152 |
| Scripts calling `Expand-7zipArchive` | 235 |
| Manifest lines reading `$bucketsdir\<bucket>\scripts` | 94 |
| Hashes: sha256 / sha1 / sha512 / md5 | 6,286 / 436 / 281 / 56 |

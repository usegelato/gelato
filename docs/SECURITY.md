# Security policy

## Reporting a vulnerability

Report it privately through GitHub:
[Security → Report a vulnerability](https://github.com/usegelato/gelato/security/advisories/new).
Don't open a public issue or pull request for it.

Include the gelato version (`gelato --version`), what an attacker needs (a malicious manifest,
bucket, download server, local access, …), and steps or a manifest that reproduce it.

You'll get a reply within a week. Once a fix is released, the advisory is published with
credit to you, unless you'd rather stay anonymous.

## Supported versions

Only the latest release gets fixes; `gelato update` installs it.

## Scope

In scope: `gelato.exe` and the shim launcher, for example:

- a download installed without its hash being checked
- an archive, manifest or persist entry writing outside the app's folder
- a manifest script running without the approval [DESIGN.md](DESIGN.md#safety) describes
- the self-update installing something other than a release built by this repository

Out of scope:

- Manifests and the apps they install: report those to the bucket that ships them.
- What an approved script or a trusted bucket does: running it is the intended behaviour.
- Attacks that need write access to the Scoop root, the config file or the user's account.

## Verifying a release

Every release zip, `gelato.exe` and `gelato-shim.exe` carries a build provenance attestation:

```powershell
gh attestation verify ~\scoop\apps\gelato\current\gelato.exe --repo usegelato/gelato
```

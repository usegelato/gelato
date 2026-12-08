use std::collections::BTreeMap;

use anyhow::Result;
use owo_colors::OwoColorize;
use serde::Serialize;

use crate::ctx::Ctx;
use crate::installed::Installed;
use crate::link::App;
use crate::lookup::{self, Found};
use crate::manifest::Arch;
use crate::output;

/// What `info` shows; `info --json` prints it as is.
#[derive(Serialize)]
struct Info {
    name: String,
    description: Option<String>,
    version: String,
    /// The bucket, or the URL or file the manifest came from.
    source: String,
    homepage: Option<String>,
    license: Option<String>,
    installed: Option<InstalledInfo>,
    binaries: Vec<String>,
    shortcuts: Vec<String>,
    environment: BTreeMap<String, String>,
    path_added: Vec<String>,
    downloads: Vec<String>,
    /// Whether it runs install scripts.
    scripts: bool,
    /// Whether its scripts run without asking (a known or trusted bucket).
    trusted: bool,
    notes: Vec<String>,
}

#[derive(Serialize)]
struct InstalledInfo {
    version: String,
    held: bool,
    dependency: bool,
    /// The version `rollback` goes back to.
    previous: Option<String>,
    path: String,
}

pub fn run(ctx: &Ctx, query: &str, json: bool) -> Result<()> {
    let found = lookup::find(ctx, query)?;
    let installed = Installed::read(&ctx.layout, &found.name)?;
    let manifest = &found.manifest;
    let arch = installed
        .as_ref()
        .and_then(|i| i.info.arch())
        .or_else(|| manifest.supported_arch(ctx.arch(None).ok()?));
    let mut info = Info {
        name: found.name.clone(),
        description: manifest.description.clone(),
        version: manifest.version.clone(),
        source: found
            .bucket
            .clone()
            .or(found.url.clone())
            .unwrap_or_default(),
        homepage: manifest.homepage.clone(),
        license: manifest.license.as_ref().map(ToString::to_string),
        installed: installed.as_ref().map(|app| InstalledInfo {
            version: app.version().to_owned(),
            held: app.info.hold,
            dependency: app.info.dependency,
            previous: app
                .previous()
                .ok()
                .flatten()
                .and_then(|p| p.version().map(str::to_owned)),
            path: app.dir.display().to_string(),
        }),
        binaries: Vec::new(),
        shortcuts: Vec::new(),
        environment: BTreeMap::new(),
        path_added: Vec::new(),
        downloads: Vec::new(),
        scripts: false,
        trusted: found.trusted,
        notes: manifest.notes.iter().cloned().collect(),
    };
    if let Some(arch) = arch {
        add_arch(ctx, &found, arch, &mut info);
    }
    if json {
        return super::print_json(&info);
    }
    print(&rows(info));
    Ok(())
}

/// What the architecture's fields add: commands, shortcuts, environment, downloads, scripts.
fn add_arch(ctx: &Ctx, found: &Found, arch: Arch, info: &mut Info) {
    let fields = found.manifest.fields(arch);
    info.binaries = fields
        .bins()
        .unwrap_or_default()
        .into_iter()
        .map(|b| b.name)
        .collect();
    info.shortcuts = fields
        .shortcuts()
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.name)
        .collect();
    let dir = ctx.layout.current(&found.name);
    let app = App {
        layout: &ctx.layout,
        name: &found.name,
        manifest: &found.manifest,
        arch,
        dir: &dir,
    };
    for (name, value) in &fields.env_set {
        info.environment.insert(name.clone(), app.substitute(value));
    }
    info.path_added = fields
        .env_add_path()
        .unwrap_or_default()
        .into_iter()
        .map(|path| dir.join(path).display().to_string())
        .collect();
    info.downloads = fields
        .downloads()
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.url)
        .collect();
    info.scripts = fields.has_scripts();
}

/// The labelled lines `info` prints.
fn rows(info: Info) -> Vec<(&'static str, String)> {
    let mut rows = vec![("Name", info.name.clone())];
    if let Some(description) = info.description {
        rows.push(("Description", description));
    }
    rows.push(("Version", info.version));
    rows.push(("Source", info.source));
    if let Some(homepage) = info.homepage {
        rows.push(("Website", homepage));
    }
    if let Some(license) = info.license {
        rows.push(("License", license));
    }
    match info.installed {
        Some(installed) => {
            let mut state = installed.version;
            if installed.held {
                state.push_str(" (held)");
            }
            if installed.dependency {
                state.push_str(" (as a dependency)");
            }
            rows.push(("Installed", state));
            if let Some(previous) = installed.previous {
                rows.push((
                    "Previous",
                    format!(
                        "{previous} (`gelato rollback {}` goes back to it)",
                        info.name
                    ),
                ));
            }
            if output::verbose() {
                rows.push(("Path", installed.path));
            }
        }
        None => rows.push(("Installed", "no".to_owned())),
    }
    if !info.binaries.is_empty() {
        rows.push(("Binaries", info.binaries.join(" | ")));
    }
    if !info.shortcuts.is_empty() {
        rows.push(("Shortcuts", info.shortcuts.join(" | ")));
    }
    for (name, value) in info.environment {
        rows.push(("Environment", format!("{name} = {value}")));
    }
    for path in info.path_added {
        rows.push(("Path added", path));
    }
    if output::verbose() {
        for url in info.downloads {
            rows.push(("Download", url));
        }
    }
    if info.scripts {
        let how = if info.trusted {
            "yes (known bucket)"
        } else {
            "yes (asks before running)"
        };
        rows.push(("Scripts", how.to_owned()));
    }
    for note in info.notes {
        rows.push(("Notes", note));
    }
    rows
}

fn print(rows: &[(&str, String)]) {
    let width = rows.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    let mut last = "";
    for (key, value) in rows {
        let label = if *key == last {
            String::new()
        } else {
            (*key).to_owned()
        };
        anstream::println!("{:width$}  {value}", label.bold());
        last = key;
    }
}

use anyhow::Result;
use owo_colors::OwoColorize;

use crate::ctx::Ctx;
use crate::installed::Installed;
use crate::link::App;
use crate::lookup::{self, Found};
use crate::manifest::Arch;
use crate::output;

pub fn run(ctx: &Ctx, query: &str) -> Result<()> {
    let found = lookup::find(ctx, query)?;
    let installed = Installed::read(&ctx.layout, &found.name)?;
    let manifest = &found.manifest;
    let arch = installed
        .as_ref()
        .and_then(|i| i.info.arch())
        .or_else(|| manifest.supported_arch(ctx.arch(None).ok()?));

    let mut rows: Vec<(&str, String)> = vec![("Name", found.name.clone())];
    if let Some(description) = &manifest.description {
        rows.push(("Description", description.clone()));
    }
    rows.push(("Version", manifest.version.clone()));
    rows.push((
        "Source",
        found
            .bucket
            .clone()
            .or(found.url.clone())
            .unwrap_or_default(),
    ));
    if let Some(homepage) = &manifest.homepage {
        rows.push(("Website", homepage.clone()));
    }
    if let Some(license) = &manifest.license {
        rows.push(("License", license.to_string()));
    }
    match &installed {
        Some(app) => {
            let mut state = app.version().to_owned();
            if app.info.hold {
                state.push_str(" (held)");
            }
            rows.push(("Installed", state));
            if let Some(previous) = app
                .previous()
                .ok()
                .flatten()
                .as_ref()
                .and_then(|p| p.version())
            {
                rows.push((
                    "Previous",
                    format!(
                        "{previous} (`gelato rollback {}` goes back to it)",
                        app.name
                    ),
                ));
            }
            if output::verbose() {
                rows.push(("Path", app.dir.display().to_string()));
            }
        }
        None => rows.push(("Installed", "no".to_owned())),
    }
    if let Some(arch) = arch {
        arch_rows(ctx, &found, arch, &mut rows);
    }
    for note in manifest.notes.iter() {
        rows.push(("Notes", note.clone()));
    }

    print(&rows);
    Ok(())
}

/// What the architecture's fields add: commands, shortcuts, environment, downloads, scripts.
fn arch_rows(ctx: &Ctx, found: &Found, arch: Arch, rows: &mut Vec<(&str, String)>) {
    let fields = found.manifest.fields(arch);
    let bins: Vec<String> = fields
        .bins()
        .unwrap_or_default()
        .into_iter()
        .map(|b| b.name)
        .collect();
    if !bins.is_empty() {
        rows.push(("Binaries", bins.join(" | ")));
    }
    let shortcuts: Vec<String> = fields
        .shortcuts()
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.name)
        .collect();
    if !shortcuts.is_empty() {
        rows.push(("Shortcuts", shortcuts.join(" | ")));
    }
    let dir = ctx.layout.current(&found.name);
    let app = App {
        layout: &ctx.layout,
        name: &found.name,
        manifest: &found.manifest,
        arch,
        dir: &dir,
    };
    for (name, value) in &fields.env_set {
        rows.push(("Environment", format!("{name} = {}", app.substitute(value))));
    }
    for path in fields.env_add_path().unwrap_or_default() {
        rows.push(("Path added", dir.join(path).display().to_string()));
    }
    if output::verbose() {
        for download in fields.downloads().unwrap_or_default() {
            rows.push(("Download", download.url));
        }
    }
    if fields.has_scripts() {
        rows.push((
            "Scripts",
            if found.trusted {
                "yes (known bucket)"
            } else {
                "yes (asks before running)"
            }
            .to_owned(),
        ));
    }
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

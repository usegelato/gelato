use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::cli::ShimCommand;
use crate::ctx::Ctx;
use crate::layout::Layout;
use crate::link::{create_shim, is_within, providers, remove_shim, shim_provider, shim_target};
use crate::manifest::validate_name;
use crate::output;

pub fn run(ctx: &Ctx, command: ShimCommand) -> Result<()> {
    let layout = &ctx.layout;
    match command {
        ShimCommand::Add { name, path, args } => add(layout, &name, &path, &args),
        ShimCommand::Rm { names } => rm(layout, &names),
        ShimCommand::List { patterns } => list(layout, &patterns),
        ShimCommand::Info { name } => info(layout, &name),
        ShimCommand::Alter { name } => alter(layout, &name),
    }
}

fn add(layout: &Layout, name: &str, path: &Path, args: &[String]) -> Result<()> {
    validate_name(name)?;
    let target = std::path::absolute(path)?;
    if !target.is_file() {
        bail!("{} doesn't exist", target.display());
    }
    let args = (!args.is_empty()).then(|| args.join(" "));
    create_shim(layout, &name.to_lowercase(), &target, args.as_deref())?;
    output::info(format!("Added shim {name} -> {}", target.display()));
    Ok(())
}

fn rm(layout: &Layout, names: &[String]) -> Result<()> {
    for name in names {
        validate_name(name)?;
        // Remove whatever the shim points to (an app's or a custom one).
        let target = shim_files(layout, &name.to_lowercase())
            .into_iter()
            .find_map(|f| shim_target(&f))
            .with_context(|| format!("no shim named '{name}'"))?;
        let owner = target.parent().map(PathBuf::from).unwrap_or_default();
        remove_shim(layout, &name.to_lowercase(), &owner)?;
        output::info(format!("Removed shim {name}"));
    }
    Ok(())
}

fn list(layout: &Layout, patterns: &[String]) -> Result<()> {
    let patterns = patterns
        .iter()
        .map(|p| regex::RegexBuilder::new(p).case_insensitive(true).build())
        .collect::<Result<Vec<_>, _>>()?;
    let mut rows = Vec::new();
    for (name, target) in all_shims(layout)? {
        if patterns.is_empty() || patterns.iter().any(|p| p.is_match(&name)) {
            let source = owner_app(layout, &target).unwrap_or_default();
            rows.push(vec![name, source, target.display().to_string()]);
        }
    }
    super::table(&["Name", "Source", "Path"], &rows);
    Ok(())
}

fn info(layout: &Layout, name: &str) -> Result<()> {
    validate_name(name)?;
    let files = shim_files(layout, &name.to_lowercase());
    let target = files
        .iter()
        .find_map(|f| shim_target(f))
        .with_context(|| format!("no shim named '{name}'"))?;
    anstream::println!("Name    {name}");
    anstream::println!("Path    {}", target.display());
    anstream::println!(
        "Source  {}",
        owner_app(layout, &target).unwrap_or_else(|| "(custom)".to_owned())
    );
    for file in files {
        anstream::println!("File    {}", file.display());
    }
    Ok(())
}

/// Switches a command to the next installed app that provides it.
fn alter(layout: &Layout, name: &str) -> Result<()> {
    validate_name(name)?;
    let _lock = layout.lock()?;
    let current = shim_files(layout, &name.to_lowercase())
        .into_iter()
        .find_map(|f| shim_target(&f));
    let current_owner = current.as_deref().and_then(|t| owner_app(layout, t));
    let providers = providers(layout, name)?;
    if providers.len() < 2 {
        bail!("no other installed app provides '{name}'");
    }
    // Switch to the next provider after the current one.
    let index = providers
        .iter()
        .position(|p| Some(&p.name) == current_owner.as_ref())
        .map_or(0, |i| (i + 1) % providers.len());
    let next = &providers[index];
    if let Some(owner) = &current_owner {
        remove_shim(layout, &name.to_lowercase(), &layout.app(owner))?;
    }
    let target = shim_provider(layout, next, name)?;
    output::info(format!("'{name}' now runs {}'s {target}", next.name));
    Ok(())
}

fn shim_files(layout: &Layout, name: &str) -> Vec<PathBuf> {
    let base = layout.shims().join(name);
    ["shim", "cmd", "ps1"]
        .iter()
        .map(|ext| PathBuf::from(format!("{}.{ext}", base.display())))
        .filter(|p| p.is_file())
        .collect()
}

/// Every shim by name, with its target.
fn all_shims(layout: &Layout) -> Result<Vec<(String, PathBuf)>> {
    let mut shims = std::collections::BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(layout.shims()) else {
        return Ok(Vec::new());
    };
    for entry in entries {
        let path = entry?.path();
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase());
        if !matches!(ext.as_deref(), Some("shim" | "cmd" | "ps1")) {
            continue;
        }
        let name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if let Some(target) = shim_target(&path) {
            shims.entry(name).or_insert(target);
        }
    }
    Ok(shims.into_iter().collect())
}

/// The installed app a path belongs to.
fn owner_app(layout: &Layout, target: &Path) -> Option<String> {
    crate::installed::app_dirs(layout)
        .ok()?
        .into_iter()
        .find(|app| is_within(target, &layout.app(app)))
}

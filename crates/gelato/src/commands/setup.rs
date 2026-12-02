use anyhow::{Context, Result};

use crate::bucket::{Bucket, known_url};
use crate::ctx::Ctx;
use crate::layout::Layout;
use crate::link::{create_shim, is_within};
use crate::output::{self, Change};

const FILES: [&str; 2] = ["gelato.exe", "gelato-shim.exe"];

/// `setup`: copies gelato into `apps\gelato\current`, shims it onto PATH and adds the main
/// bucket. Safe to run again (also repairs a missing PATH entry).
pub fn run(ctx: &Ctx) -> Result<()> {
    let layout = &ctx.layout;
    let _lock = layout.lock()?;
    let exe = std::env::current_exe()?;
    let from = exe.parent().context("gelato.exe has no folder")?;
    let home = layout.current("gelato");
    if !is_within(&exe, &layout.app("gelato")) {
        std::fs::create_dir_all(&home)?;
        for file in FILES {
            std::fs::copy(from.join(file), home.join(file))
                .with_context(|| format!("can't copy {file} to {}", home.display()))?;
        }
    }
    create_shim(layout, "gelato", &home.join("gelato.exe"), None)?;
    output::change(&Change::Added, "gelato", Layout::friendly(&home));

    if Bucket::all(layout)?.is_empty() {
        let url = known_url("main").context("main bucket unknown")?;
        Bucket::add(layout, "main", url)?;
        output::change(&Change::Added, "main", "bucket");
    }
    output::info(format!(
        "gelato is ready; open a new terminal if `gelato` isn't found yet ({} was added to PATH)",
        Layout::friendly(&layout.shims())
    ));
    Ok(())
}

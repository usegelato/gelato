use std::time::Instant;

use anyhow::{Context, Result};

use crate::bucket::{Bucket, KNOWN, known_url};
use crate::cli::BucketCommand;
use crate::ctx::Ctx;
use crate::output::{self, Change};

pub fn run(ctx: &Ctx, command: BucketCommand) -> Result<()> {
    match command {
        BucketCommand::Add { name, repo } => {
            let _lock = ctx.layout.lock()?;
            let url = match repo {
                Some(repo) => repo,
                None => known_url(&name)
                    .with_context(|| {
                        format!("'{name}' isn't a known bucket; give its repository URL")
                    })?
                    .to_owned(),
            };
            let start = Instant::now();
            let spinner = output::spinner(format!("Cloning {url}"));
            let result = Bucket::add(&ctx.layout, &name, &url);
            spinner.finish_and_clear();
            let bucket = result?;
            let count = bucket.manifests()?.len();
            output::summary(format!("Added bucket {name}"), start.elapsed());
            output::change(
                &Change::Added,
                &name,
                format!("{} from {url}", output::count(count, "manifest")),
            );
            Ok(())
        }
        BucketCommand::List => {
            let mut rows = Vec::new();
            for bucket in Bucket::all(&ctx.layout)? {
                rows.push(vec![
                    bucket.name.clone(),
                    bucket
                        .url()
                        .unwrap_or_else(|| bucket.path.display().to_string()),
                    bucket.updated().map(super::format_time).unwrap_or_default(),
                    bucket
                        .manifests()
                        .map(|m| m.len().to_string())
                        .unwrap_or_default(),
                ]);
            }
            super::table(&["Name", "Source", "Updated", "Manifests"], &rows);
            Ok(())
        }
        BucketCommand::Known => {
            for (name, _) in KNOWN {
                anstream::println!("{name}");
            }
            Ok(())
        }
        BucketCommand::Rm { name } => {
            let _lock = ctx.layout.lock()?;
            let bucket = Bucket::find(&ctx.layout, &name)?
                .with_context(|| format!("bucket '{name}' isn't added"))?;
            bucket.remove()?;
            output::change(&Change::Removed, &name, "bucket");
            Ok(())
        }
    }
}

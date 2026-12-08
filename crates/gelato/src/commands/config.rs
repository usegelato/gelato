use anyhow::{Context, Result};
use serde_json::Value;

use crate::ctx::Ctx;
use crate::schedule::{self, Schedule};

/// `config`, `config <name>`, `config <name> <value>`, `config rm <name>`. Gelato's own
/// settings are checked before they are saved; `auto_update` also (un)registers its task.
pub fn run(ctx: &Ctx, name: Option<&str>, value: Option<String>) -> Result<()> {
    let mut config = crate::config::Config::load()?;
    match (name, value) {
        (None, _) => {
            for (key, value) in config.values() {
                anstream::println!("{key} = {}", display(value));
            }
        }
        (Some("rm"), Some(key)) => {
            config
                .remove(&key)
                .with_context(|| format!("'{key}' isn't set"))?;
            if key.eq_ignore_ascii_case("auto_update") {
                schedule::apply(ctx, None)?;
            }
            config.save()?;
        }
        (Some(key), None) => match config.get(key) {
            Some(value) => anstream::println!("{}", display(value)),
            None => crate::output::info(format!("'{key}' isn't set")),
        },
        (Some(key), Some(value)) => {
            match key.to_ascii_lowercase().as_str() {
                "auto_update" => {
                    let schedule = Schedule::parse(&value)?;
                    schedule::apply(ctx, schedule)?;
                    if schedule.is_none() {
                        config.remove(key);
                        return config.save();
                    }
                }
                "auto_refresh" => {
                    super::update::refresh_after(Some(&Value::String(value.clone())))?;
                }
                _ => {}
            }
            config.set(key, &value);
            config.save()?;
        }
    }
    Ok(())
}

fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

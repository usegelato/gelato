use anyhow::{Context, Result};
use serde_json::Value;

/// `config`, `config <name>`, `config <name> <value>`, `config rm <name>`.
pub fn run(name: Option<&str>, value: Option<String>) -> Result<()> {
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
            config.save()?;
        }
        (Some(key), None) => match config.get(key) {
            Some(value) => anstream::println!("{}", display(value)),
            None => crate::output::info(format!("'{key}' isn't set")),
        },
        (Some(key), Some(value)) => {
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

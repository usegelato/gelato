//! Scoop's user configuration file, shared with Scoop: `~\.config\scoop\config.json`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Debug, Default)]
pub struct Config {
    path: PathBuf,
    values: Map<String, Value>,
}

impl Config {
    /// Loads the config file; a missing file is an empty config.
    pub fn load() -> Result<Self> {
        let path = config_dir()?.join("config.json");
        let values = match std::fs::read_to_string(&path) {
            Ok(json) => serde_json::from_str(json.trim_start_matches('\u{feff}'))
                .with_context(|| format!("invalid config file {}", path.display()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Map::new(),
            Err(err) => return Err(err).with_context(|| format!("can't read {}", path.display())),
        };
        Ok(Self { path, values })
    }

    /// Looks a key up case-insensitively (Scoop lowercases keys, older versions didn't).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    #[must_use]
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    /// A list: a JSON array of strings, or a string of names separated by commas or spaces
    /// (as `gelato config <key> a,b` stores it).
    #[must_use]
    pub fn get_list(&self, key: &str) -> Vec<String> {
        match self.get(key) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            Some(Value::String(s)) => s
                .split([',', ' '])
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Sets a key; `"true"`/`"false"` become booleans, as in Scoop.
    pub fn set(&mut self, key: &str, value: &str) {
        let value = match value.to_ascii_lowercase().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::String(value.to_owned()),
        };
        self.set_value(key, value);
    }

    /// Sets a key to a raw JSON value (preserving arrays, booleans, numbers during `import`).
    pub fn set_value(&mut self, key: &str, value: Value) {
        self.remove(key);
        self.values.insert(key.to_ascii_lowercase(), value);
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let existing = self
            .values
            .keys()
            .find(|k| k.eq_ignore_ascii_case(key))
            .cloned()?;
        self.values.remove(&existing)
    }

    #[must_use]
    pub fn values(&self) -> &Map<String, Value> {
        &self.values
    }

    /// Writes the file with Scoop's four-space indentation.
    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        self.values
            .serialize(&mut serde_json::Serializer::with_formatter(
                &mut out, formatter,
            ))?;
        std::fs::write(&self.path, out)
            .with_context(|| format!("can't write {}", self.path.display()))
    }
}

/// `$XDG_CONFIG_HOME\scoop`, else `~\.config\scoop`, like Scoop.
fn config_dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => home_dir()?.join(".config"),
    };
    Ok(base.join("scoop"))
}

pub fn home_dir() -> Result<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .context("USERPROFILE is not set")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_case_insensitive_and_booleans_parsed() {
        let mut config = Config::default();
        config.set("Use_Lessmsi", "TRUE");
        assert_eq!(config.get("use_lessmsi"), Some(&Value::Bool(true)));
        assert_eq!(config.values().keys().next().unwrap(), "use_lessmsi");
        config.set("root_path", "D:\\scoop");
        assert_eq!(config.get_str("ROOT_PATH"), Some("D:\\scoop"));
        assert!(config.remove("Root_Path").is_some());
        assert!(config.get("root_path").is_none());
    }

    #[test]
    fn lists_come_as_arrays_or_text() {
        let mut config = Config::default();
        assert_eq!(config.get_list("trusted_buckets"), Vec::<String>::new());
        config.set("trusted_buckets", "a, b,,c");
        assert_eq!(config.get_list("trusted_buckets"), ["a", "b", "c"]);
        config
            .values
            .insert("trusted_buckets".into(), serde_json::json!(["x", 1, "y"]));
        assert_eq!(config.get_list("trusted_buckets"), ["x", "y"]);
        config
            .values
            .insert("trusted_buckets".into(), serde_json::json!(true));
        assert_eq!(config.get_list("trusted_buckets"), Vec::<String>::new());
    }
}

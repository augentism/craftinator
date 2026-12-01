//! Saved strategies: one JSON file per strategy in a folder, by default
//! `<Documents>/craftinator` (created on first use).

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub struct Store {
    dir: PathBuf,
}

/// The default folder: `<Documents>/craftinator`, falling back to `~/craftinator`.
pub fn default_dir() -> PathBuf {
    dirs::document_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")).join("craftinator")
}

/// Turn a strategy name into a safe file stem (no path separators, no
/// leading dots, no control characters).
pub fn file_stem(name: &str) -> Result<String> {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_.()+&,'#".contains(c) { c } else { '_' })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim().to_string();
    if cleaned.is_empty() {
        bail!("the strategy needs a name");
    }
    if cleaned.chars().count() > 120 {
        bail!("name is too long (max 120 characters)");
    }
    Ok(cleaned)
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn ensure_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))
    }

    fn path_for(&self, name: &str) -> Result<PathBuf> {
        Ok(self.dir.join(format!("{}.json", file_stem(name)?)))
    }

    /// All saved strategies, most recently modified first.
    pub fn list(&self) -> Result<Value> {
        self.ensure_dir()?;
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let parsed: Option<Value> = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok());
            let (base, states, ok) = match &parsed {
                Some(v) => (
                    v["item"]["base"].as_str().unwrap_or("").to_string(),
                    v["states"].as_object().map_or(0, |o| o.len()),
                    v["states"].is_object() && v["item"].is_object(),
                ),
                None => (String::new(), 0, false),
            };
            out.push(json!({ "name": name, "modified": modified, "base": base, "states": states, "valid": ok }));
        }
        out.sort_by(|a, b| b["modified"].as_u64().cmp(&a["modified"].as_u64()));
        Ok(json!({ "dir": self.dir.display().to_string(), "strategies": out }))
    }

    pub fn load(&self, name: &str) -> Result<Value> {
        let path = self.path_for(name)?;
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", path.display()))
    }

    /// Save under `name`. Refuses to replace an existing file unless `overwrite`.
    pub fn save(&self, name: &str, mut strategy: Value, overwrite: bool) -> Result<Value> {
        self.ensure_dir()?;
        let stem = file_stem(name)?;
        let path = self.dir.join(format!("{stem}.json"));
        if path.exists() && !overwrite {
            bail!("exists: a strategy named \"{stem}\" already exists");
        }
        if !strategy.is_object() {
            bail!("strategy must be a JSON object");
        }
        if !strategy["ui"].is_object() {
            strategy["ui"] = json!({});
        }
        strategy["ui"]["name"] = json!(stem);
        let text = serde_json::to_string_pretty(&strategy)?;
        // Write to a temp file then rename, so a crash never leaves a half-written file.
        let tmp = self.dir.join(format!(".{stem}.json.tmp"));
        std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("saving {}", path.display()))?;
        Ok(json!({ "name": stem, "path": path.display().to_string() }))
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        let path = self.path_for(name)?;
        if !path.exists() {
            return Err(anyhow!("no strategy named \"{name}\""));
        }
        std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sanitized() {
        assert_eq!(file_stem("  Flask alt/aug  ").unwrap(), "Flask alt_aug");
        assert_eq!(file_stem("../../etc/passwd").unwrap(), "_.._etc_passwd");
        assert_eq!(file_stem("..hidden").unwrap(), "hidden");
        assert!(file_stem("   ").is_err());
        assert!(file_stem("...").is_err());
    }

    #[test]
    fn save_list_load_delete() {
        let dir = std::env::temp_dir().join(format!("craftinator-store-test-{}", std::process::id()));
        let s = Store::new(dir.clone());
        s.save("My flask", json!({"item": {"base": "Quicksilver Flask"}, "states": {}}), false).unwrap();
        assert!(s.save("My flask", json!({}), false).is_err(), "must not overwrite silently");
        s.save("My flask", json!({"item": {"base": "Diamond Flask"}, "states": {"a": {}}}), true).unwrap();
        let l = s.list().unwrap();
        assert_eq!(l["strategies"][0]["name"], "My flask");
        assert_eq!(l["strategies"][0]["base"], "Diamond Flask");
        assert_eq!(s.load("My flask").unwrap()["ui"]["name"], "My flask");
        s.delete("My flask").unwrap();
        assert_eq!(s.list().unwrap()["strategies"].as_array().unwrap().len(), 0);
        std::fs::remove_dir_all(dir).ok();
    }
}

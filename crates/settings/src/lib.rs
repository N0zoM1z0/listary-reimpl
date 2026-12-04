//! Settings for listary-reimpl.
//!
//! * [`model`] — the settings tree and its built-in defaults
//! * [`history`] — usage history (recent folders, frecency boost, query picks)
//! * [`import`] — read-only import of a Listary profile
//! * [`Store`] — JSON files in the app's data directory

pub mod history;
pub mod import;
pub mod model;

pub use history::History;
pub use model::Settings;

use std::path::{Path, PathBuf};

/// Settings and history files under one directory
/// (`%APPDATA%\listary-reimpl` on Windows).
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    /// `%APPDATA%\listary-reimpl` (or `$XDG_CONFIG_HOME`/`~/.config` elsewhere).
    pub fn default_location() -> Store {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        Store::new(base.join("listary-reimpl"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    pub fn history_path(&self) -> PathBuf {
        self.dir.join("history.json")
    }

    pub fn index_path(&self) -> PathBuf {
        self.dir.join("index.lrix")
    }

    /// Load settings; missing file → defaults (unknown fields are ignored,
    /// missing ones take their defaults).
    pub fn load_settings(&self) -> std::io::Result<Settings> {
        load_json(&self.settings_path())
    }

    pub fn save_settings(&self, s: &Settings) -> std::io::Result<()> {
        save_json(&self.settings_path(), s)
    }

    pub fn load_history(&self) -> std::io::Result<History> {
        load_json(&self.history_path())
    }

    pub fn save_history(&self, h: &History) -> std::io::Result<()> {
        save_json(&self.history_path(), h)
    }
}

fn load_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> std::io::Result<T> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

fn save_json<T: serde::Serialize>(path: &Path, v: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v).map_err(std::io::Error::other)?)?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_defaults() {
        let dir = std::env::temp_dir().join(format!("lr-store-{}", std::process::id()));
        let store = Store::new(&dir);
        assert_eq!(store.load_settings().unwrap(), Settings::default());
        let mut s = Settings::default();
        s.search.fuzzy = true;
        store.save_settings(&s).unwrap();
        assert_eq!(store.load_settings().unwrap(), s);
        // Partial files keep defaults for missing fields.
        std::fs::write(store.settings_path(), r#"{"search":{"fuzzy":true}}"#).unwrap();
        let p = store.load_settings().unwrap();
        assert!(p.search.fuzzy);
        assert_eq!(p.search.max_results, 50);
        assert!(p.filter("doc").is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

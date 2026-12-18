//! Persisted UI language, stored next to the other app settings.
use std::path::{Path, PathBuf};

pub fn default_path() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/ops-toolbox/lang")
}

/// "vi" if the file says so, otherwise "en" (also when missing or unreadable).
pub fn load(path: &Path) -> &'static str {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim() == "vi" => "vi",
        _ => "en",
    }
}

pub fn save(path: &Path, code: &str) -> Result<(), String> {
    ops_core::atomic_write(path, code).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_english_and_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x/lang");
        assert_eq!(load(&p), "en");
        save(&p, "vi").unwrap();
        assert_eq!(load(&p), "vi");
        std::fs::write(&p, "fr").unwrap();
        assert_eq!(load(&p), "en");
    }
}

//! Persisted colour theme, stored next to the other app settings.
use std::path::{Path, PathBuf};

/// The order of the theme box: 0 follows the system.
const NAMES: [&str; 3] = ["system", "light", "dark"];

pub fn default_path() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/ops-toolbox/theme")
}

/// The saved choice; "system" when missing or unreadable.
pub fn load(path: &Path) -> i32 {
    let saved = std::fs::read_to_string(path).unwrap_or_default();
    NAMES.iter().position(|n| *n == saved.trim()).map_or(0, |i| i as i32)
}

pub fn save(path: &Path, mode: i32) -> Result<(), String> {
    let name = usize::try_from(mode).ok().and_then(|i| NAMES.get(i)).unwrap_or(&NAMES[0]);
    ops_core::atomic_write(path, name).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_system_until_told_otherwise() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x/theme");
        assert_eq!(load(&p), 0);
        save(&p, 2).unwrap();
        assert_eq!(load(&p), 2);
        save(&p, 9).unwrap();
        assert_eq!(load(&p), 0);
    }
}

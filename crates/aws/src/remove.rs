//! Remove a profile from ~/.aws/config and ~/.aws/credentials, with `.ops-bak` backups.
use ops_core::{atomic_write, Error, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RemoveReport {
    pub config_changed: bool,
    pub credentials_changed: bool,
}

pub(crate) fn header_inner(line: &str) -> Option<&str> {
    let t = line.trim();
    t.strip_prefix('[')?.strip_suffix(']').map(str::trim)
}

pub(crate) fn is_config_header_for(inner: &str, name: &str) -> bool {
    match inner.strip_prefix("profile") {
        Some(rest) if rest.starts_with(char::is_whitespace) => rest.trim() == name,
        _ => name == "default" && inner == "default",
    }
}

/// Drop sections matching `pred` (header up to the next header); everything else is kept byte for byte.
fn remove_sections(text: &str, pred: impl Fn(&str) -> bool) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let (mut skipping, mut removed) = (false, false);
    for seg in text.split_inclusive('\n') {
        if let Some(inner) = header_inner(seg) {
            skipping = pred(inner);
            removed |= skipping;
        }
        if !skipping {
            out.push_str(seg);
        }
    }
    (out, removed)
}

pub fn remove_from_config(text: &str, name: &str) -> (String, bool) {
    remove_sections(text, |h| is_config_header_for(h, name))
}

pub fn remove_from_credentials(text: &str, name: &str) -> (String, bool) {
    remove_sections(text, |h| h == name)
}

/// Names of profiles in config that use `name` as their `source_profile`.
pub fn dependents_in(config: &str, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for line in config.lines() {
        if let Some(inner) = header_inner(line) {
            cur = inner.strip_prefix("profile").map(|r| r.trim().to_string()).or_else(|| (inner == "default").then(|| "default".into()));
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        if let (Some(c), Some((k, v))) = (&cur, line.split_once('=')) {
            if k.trim() == "source_profile" && v.trim() == name && c != name {
                out.push(c.clone());
            }
        }
    }
    out
}

pub fn backup_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".ops-bak");
    PathBuf::from(s)
}

pub(crate) fn read_opt(p: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(p) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Back up both files (if anything will change) before editing. Touch nothing when no section matches.
pub fn remove_profile(config_path: &Path, credentials_path: &Path, name: &str) -> Result<RemoveReport> {
    let cfg = read_opt(config_path)?;
    let cred = read_opt(credentials_path)?;
    let new_cfg = cfg.as_deref().map(|t| remove_from_config(t, name));
    let new_cred = cred.as_deref().map(|t| remove_from_credentials(t, name));
    let cfg_changed = new_cfg.as_ref().is_some_and(|(_, r)| *r);
    let cred_changed = new_cred.as_ref().is_some_and(|(_, r)| *r);

    // Back up both originals first so they can be restored from the same point in time.
    if cfg_changed || cred_changed {
        if let Some(t) = &cfg {
            atomic_write(&backup_path(config_path), t)?;
        }
        if let Some(t) = &cred {
            atomic_write(&backup_path(credentials_path), t)?;
        }
    }
    if let (true, Some((t, _))) = (cfg_changed, &new_cfg) {
        atomic_write(config_path, t)?;
    }
    if let (true, Some((t, _))) = (cred_changed, &new_cred) {
        atomic_write(credentials_path, t)?;
    }
    Ok(RemoveReport { config_changed: cfg_changed, credentials_changed: cred_changed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const CFG: &str = "[default]\nregion = us-east-1\n\n[profile stock-dev]\nregion = ap-northeast-1\n\n[profile stock-dev-oauth]\nlogin_session = arn:x\n\n[sso-session s]\nsso_start_url = https://x\n\n[profile rolep]\nrole_arn = arn:r\nsource_profile = stock-dev\n";
    const CRED: &str = "[stock-dev]\naws_access_key_id = AKIA\naws_secret_access_key = SECRET\n\n[stock-dev-oauth]\naws_access_key_id = K2\n";

    #[test]
    fn removes_only_the_exact_section_and_keeps_other_bytes() {
        let (out, removed) = remove_from_config(CFG, "stock-dev");
        assert!(removed);
        assert!(!out.contains("[profile stock-dev]\n") && !out.contains("ap-northeast-1"));
        assert!(out.contains("[profile stock-dev-oauth]") && out.contains("[sso-session s]") && out.contains("[default]"));
        // Re-inserting the removed section must reproduce the original.
        let removed_part = "[profile stock-dev]\nregion = ap-northeast-1\n\n";
        assert_eq!(out.replacen("[profile stock-dev-oauth]", &format!("{removed_part}[profile stock-dev-oauth]"), 1), CFG);

        let (c2, r2) = remove_from_credentials(CRED, "stock-dev");
        assert!(r2 && !c2.contains("SECRET") && c2.contains("[stock-dev-oauth]") && c2.contains("K2"));
    }

    #[test]
    fn default_and_whitespace_variants_and_no_match() {
        let (out, r) = remove_from_config(CFG, "default");
        assert!(r && !out.contains("[default]") && out.starts_with("[profile stock-dev]"));
        let (out, r) = remove_from_config("[ profile   x ]\nregion=1\n", "x");
        assert!(r && out.is_empty());
        let (out, r) = remove_from_config(CFG, "nope");
        assert!(!r && out == CFG);
        let (out, r) = remove_from_config(CFG, "stock"); // a prefix must not match
        assert!(!r && out == CFG);
    }

    #[test]
    fn dependents_found() {
        assert_eq!(dependents_in(CFG, "stock-dev"), ["rolep"]);
        assert!(dependents_in(CFG, "rolep").is_empty());
    }

    #[test]
    fn remove_profile_backs_up_both_files_privately_then_edits() {
        let d = tempfile::tempdir().unwrap();
        let (c, k) = (d.path().join("config"), d.path().join("credentials"));
        std::fs::write(&c, CFG).unwrap();
        std::fs::write(&k, CRED).unwrap();
        let r = remove_profile(&c, &k, "stock-dev").unwrap();
        assert_eq!(r, RemoveReport { config_changed: true, credentials_changed: true });
        assert_eq!(std::fs::read_to_string(backup_path(&c)).unwrap(), CFG);
        assert_eq!(std::fs::read_to_string(backup_path(&k)).unwrap(), CRED);
        assert_eq!(std::fs::metadata(backup_path(&k)).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!std::fs::read_to_string(&k).unwrap().contains("SECRET"));
        assert!(!std::fs::read_to_string(&c).unwrap().contains("[profile stock-dev]\n"));
    }

    #[test]
    fn missing_profile_or_files_touch_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (c, k) = (d.path().join("config"), d.path().join("credentials"));
        assert_eq!(remove_profile(&c, &k, "x").unwrap(), RemoveReport::default());
        std::fs::write(&c, CFG).unwrap();
        assert_eq!(remove_profile(&c, &k, "nope").unwrap(), RemoveReport::default());
        assert!(!backup_path(&c).exists());
        assert_eq!(std::fs::read_to_string(&c).unwrap(), CFG);
    }

    #[test]
    fn credentials_only_profile_is_removed() {
        let d = tempfile::tempdir().unwrap();
        let (c, k) = (d.path().join("config"), d.path().join("credentials"));
        std::fs::write(&k, CRED).unwrap();
        let r = remove_profile(&c, &k, "stock-dev").unwrap();
        assert_eq!(r, RemoveReport { config_changed: false, credentials_changed: true });
    }
}

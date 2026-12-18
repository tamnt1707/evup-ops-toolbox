use ops_core::Result;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileKind {
    Static,
    Sso,
    LoginSession,
    Role,
    Other,
}

impl ProfileKind {
    /// Non-interactive profiles that are safe to check automatically in the background.
    pub fn auto_checkable(&self) -> bool {
        matches!(self, ProfileKind::Static | ProfileKind::Sso | ProfileKind::LoginSession)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub kind: ProfileKind,
    pub region: Option<String>,
}

/// Minimal INI parser -> (section, key -> value). Keeps only the needed keys, never secrets.
fn parse_ini(text: &str, strip_profile_prefix: bool) -> BTreeMap<String, BTreeMap<String, String>> {
    const KEYS: &[&str] = &[
        "region", "login_session", "sso_session", "sso_start_url", "sso_account_id",
        "role_arn", "source_profile", "credential_process", "mfa_serial",
        "aws_access_key_id",
    ];
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut cur: Option<String> = None;
    for raw in text.lines() {
        // Indented lines are sub-settings (e.g. `s3 =` ... `  region = x`), not profile keys.
        if raw.starts_with(char::is_whitespace) && !raw.trim().is_empty() && !raw.trim().starts_with('[') {
            continue;
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let inner = inner.trim();
            let name = if strip_profile_prefix {
                match inner.strip_prefix("profile ") {
                    Some(n) => Some(n.trim().to_string()),
                    None if inner == "default" => Some("default".to_string()),
                    None => None, // [sso-session x], [services x]...
                }
            } else {
                Some(inner.to_string())
            };
            cur = name;
            if let Some(n) = &cur {
                out.entry(n.clone()).or_default();
            }
            continue;
        }
        if let (Some(sec), Some((k, v))) = (&cur, line.split_once('=')) {
            let k = k.trim();
            if KEYS.contains(&k) {
                // aws_access_key_id only records that a key exists; its value is not stored.
                let v = if k == "aws_access_key_id" { String::new() } else { v.trim().to_string() };
                out.get_mut(sec).unwrap().insert(k.to_string(), v);
            }
        }
    }
    out
}

pub fn parse_profiles(config: &str, credentials: &str) -> Vec<Profile> {
    let cfg = parse_ini(config, true);
    let cred = parse_ini(credentials, false);
    let mut names: Vec<&String> = cfg.keys().chain(cred.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|n| {
            let empty = BTreeMap::new();
            let c = cfg.get(n).unwrap_or(&empty);
            let k = cred.get(n).unwrap_or(&empty);
            let kind = if c.contains_key("role_arn") || c.contains_key("source_profile") {
                ProfileKind::Role
            } else if c.contains_key("credential_process") {
                ProfileKind::Other
            } else if c.contains_key("login_session") {
                ProfileKind::LoginSession
            } else if c.contains_key("sso_session") || c.contains_key("sso_start_url") {
                ProfileKind::Sso
            } else if k.contains_key("aws_access_key_id") || c.contains_key("aws_access_key_id") {
                ProfileKind::Static
            } else {
                ProfileKind::Other
            };
            Profile {
                name: n.clone(),
                kind,
                region: c.get("region").cloned().filter(|r| !r.is_empty()),
            }
        })
        .collect()
}

pub fn load_profiles(config_path: &Path, credentials_path: &Path) -> Result<Vec<Profile>> {
    let read = |p: &Path| match std::fs::read_to_string(p) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(ops_core::Error::Io(e)),
    };
    Ok(parse_profiles(&read(config_path)?, &read(credentials_path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = "[profile stock-dev]\nregion = ap-northeast-1\n[profile stock-dev-oauth]\nlogin_session = arn:aws:iam::1:user/x\nregion = ap-northeast-1\n";
    const CRED: &str = "[stock-dev]\naws_access_key_id = AKIASECRET\naws_secret_access_key = TOPSECRET\n";

    fn find<'a>(v: &'a [Profile], n: &str) -> &'a Profile {
        v.iter().find(|p| p.name == n).unwrap()
    }

    #[test]
    fn real_machine_profiles() {
        let v = parse_profiles(CFG, CRED);
        assert_eq!(v.len(), 2);
        assert_eq!(find(&v, "stock-dev").kind, ProfileKind::Static);
        assert_eq!(find(&v, "stock-dev-oauth").kind, ProfileKind::LoginSession);
        assert_eq!(find(&v, "stock-dev").region.as_deref(), Some("ap-northeast-1"));
    }

    #[test]
    fn kinds_sso_role_default_and_comments() {
        let cfg = "# c\n; c\n\n[default]\nregion=us-east-1\n[profile a]\nsso_session = s\n[profile b]\nrole_arn = arn:x\nsource_profile = a\n[sso-session s]\nsso_start_url = https://x\n[profile c]\nsso_start_url = https://x\n";
        let v = parse_profiles(cfg, "");
        assert_eq!(find(&v, "default").region.as_deref(), Some("us-east-1"));
        assert_eq!(find(&v, "a").kind, ProfileKind::Sso);
        assert_eq!(find(&v, "b").kind, ProfileKind::Role);
        assert_eq!(find(&v, "c").kind, ProfileKind::Sso);
        assert!(v.iter().all(|p| p.name != "s"), "sso-session không phải profile");
    }

    #[test]
    fn credentials_only_profile_listed_once_and_no_secret() {
        let v = parse_profiles("", CRED);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].kind, ProfileKind::Static);
        assert!(!format!("{v:?}").contains("AKIASECRET"));
        assert!(!format!("{v:?}").contains("TOPSECRET"));
    }

    #[test]
    fn indented_subsettings_do_not_override_region() {
        let cfg = "[profile a]\nregion = us-east-1\ns3 =\n    region = eu-west-1\n";
        assert_eq!(parse_profiles(cfg, "")[0].region.as_deref(), Some("us-east-1"));
    }

    #[test]
    fn auto_checkable_only_non_interactive() {
        assert!(ProfileKind::Static.auto_checkable());
        assert!(ProfileKind::Sso.auto_checkable());
        assert!(ProfileKind::LoginSession.auto_checkable());
        assert!(!ProfileKind::Role.auto_checkable());
        assert!(!ProfileKind::Other.auto_checkable());
    }

    #[test]
    fn load_missing_files_is_empty() {
        let d = tempfile::tempdir().unwrap();
        let v = load_profiles(&d.path().join("c"), &d.path().join("k")).unwrap();
        assert!(v.is_empty());
    }
}

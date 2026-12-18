//! Rename and add profiles in ~/.aws/config and ~/.aws/credentials, with `.ops-bak` backups.
//! Errors are Vietnamese strings shown directly to the user; they never contain secrets.
use ops_core::tr;
use crate::profile::parse_profiles;
use crate::remove::{backup_path, header_inner, is_config_header_for, read_opt};
use ops_core::atomic_write;
use std::path::Path;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RenameReport {
    pub config_changed: bool,
    pub credentials_changed: bool,
    /// Other profiles whose `source_profile` pointed at the old name and were updated to the new one.
    pub updated_dependents: Vec<String>,
}

/// A valid profile name: letters, digits, '.', '_', '-', not starting with '-' or '.', and not "default".
pub fn valid_profile_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err(tr!("A profile name is 1–64 characters", "Tên profile phải dài 1–64 ký tự"));
    }
    if name == "default" {
        return Err(tr!("The name \"default\" cannot be used here", "Không dùng tên \"default\" ở đây"));
    }
    if name.starts_with(['-', '.']) || !name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        return Err(tr!("A profile name may only contain letters, digits, '.', '_', '-' and cannot start with '-' or '.'", "Tên profile chỉ gồm chữ, số, '.', '_', '-' và không bắt đầu bằng '-' hay '.'"));
    }
    Ok(())
}

fn eol(seg: &str) -> &str {
    if seg.ends_with("\r\n") {
        "\r\n"
    } else if seg.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

/// Replace the header of sections matching `pred` with `new_header`; returns (new text, changed).
fn rename_header(text: &str, pred: impl Fn(&str) -> bool, new_header: &str) -> (String, bool) {
    let mut out = String::with_capacity(text.len() + 16);
    let mut changed = false;
    for seg in text.split_inclusive('\n') {
        match header_inner(seg) {
            Some(inner) if pred(inner) => {
                out.push_str(new_header);
                out.push_str(eol(seg));
                changed = true;
            }
            _ => out.push_str(seg),
        }
    }
    (out, changed)
}

/// Rename `[profile old]` to `[profile new]` and `source_profile = old` to `= new` in other profiles.
pub fn rename_in_config(text: &str, old: &str, new: &str) -> (String, bool) {
    let (renamed, header_changed) = rename_header(text, |h| is_config_header_for(h, old), &format!("[profile {new}]"));
    let mut out = String::with_capacity(renamed.len());
    let mut deps_changed = false;
    for seg in renamed.split_inclusive('\n') {
        let line = seg.trim_end_matches(['\r', '\n']);
        let is_dep = !line.starts_with(char::is_whitespace)
            && line.split_once('=').is_some_and(|(k, v)| k.trim() == "source_profile" && v.trim() == old);
        if is_dep {
            out.push_str(&format!("source_profile = {new}{}", eol(seg)));
            deps_changed = true;
        } else {
            out.push_str(seg);
        }
    }
    (out, header_changed || deps_changed)
}

pub fn rename_in_credentials(text: &str, old: &str, new: &str) -> (String, bool) {
    rename_header(text, |h| h == old, &format!("[{new}]"))
}

/// Write `cfg` and `cred` (when given) after backing up both originals. `None` = leave that file alone.
fn write_both(
    config_path: &Path,
    credentials_path: &Path,
    old_cfg: &Option<String>,
    old_cred: &Option<String>,
    new_cfg: Option<&str>,
    new_cred: Option<&str>,
) -> Result<(), String> {
    let io = |e: ops_core::Error| tr!("could not write the file: {e}", "không ghi được file: {e}");
    if let Some(t) = old_cfg {
        atomic_write(&backup_path(config_path), t).map_err(io)?;
    }
    if let Some(t) = old_cred {
        atomic_write(&backup_path(credentials_path), t).map_err(io)?;
    }
    if let Some(t) = new_cred {
        atomic_write(credentials_path, t).map_err(io)?;
    }
    if let Some(t) = new_cfg {
        atomic_write(config_path, t).map_err(io)?;
    }
    Ok(())
}

fn read2(config_path: &Path, credentials_path: &Path) -> Result<(Option<String>, Option<String>), String> {
    let r = |p: &Path| read_opt(p).map_err(|e| tr!("could not read {}: {e}", "không đọc được {}: {e}", p.display()));
    Ok((r(config_path)?, r(credentials_path)?))
}

fn names_of(cfg: &Option<String>, cred: &Option<String>) -> Vec<String> {
    parse_profiles(cfg.as_deref().unwrap_or(""), cred.as_deref().unwrap_or("")).into_iter().map(|p| p.name).collect()
}

pub fn rename_profile(config_path: &Path, credentials_path: &Path, old: &str, new: &str) -> Result<RenameReport, String> {
    if old == "default" {
        return Err(tr!("The \"default\" profile cannot be renamed", "Không đổi tên profile \"default\""));
    }
    valid_profile_name(new)?;
    let (cfg, cred) = read2(config_path, credentials_path)?;
    let names = names_of(&cfg, &cred);
    if !names.iter().any(|n| n == old) {
        return Err(tr!("Profile \"{old}\" not found", "Không tìm thấy profile \"{old}\""));
    }
    if names.iter().any(|n| n == new) {
        return Err(tr!("Profile \"{new}\" already exists", "Đã có profile tên \"{new}\""));
    }
    let updated_dependents = crate::dependents_in(cfg.as_deref().unwrap_or(""), old);
    let new_cfg = cfg.as_deref().map(|t| rename_in_config(t, old, new));
    let new_cred = cred.as_deref().map(|t| rename_in_credentials(t, old, new));
    let cfg_changed = new_cfg.as_ref().is_some_and(|(_, c)| *c);
    let cred_changed = new_cred.as_ref().is_some_and(|(_, c)| *c);
    if cfg_changed || cred_changed {
        write_both(
            config_path,
            credentials_path,
            &cfg,
            &cred,
            new_cfg.as_ref().filter(|(_, c)| *c).map(|(t, _)| t.as_str()),
            new_cred.as_ref().filter(|(_, c)| *c).map(|(t, _)| t.as_str()),
        )?;
    }
    Ok(RenameReport { config_changed: cfg_changed, credentials_changed: cred_changed, updated_dependents })
}

pub struct SsoSpec<'a> {
    pub name: &'a str,
    pub start_url: &'a str,
    pub sso_region: &'a str,
    pub account_id: &'a str,
    pub role_name: &'a str,
    /// Default region of the profile (optional; empty = omit).
    pub region: &'a str,
}

fn region_ok(r: &str) -> bool {
    !r.is_empty() && r.len() <= 30 && r.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn single_line_ok(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

/// Append a section, keeping a blank line before it and a trailing '\n'.
fn append_section(text: &str, block: &str) -> String {
    let mut out = text.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(block);
    out
}

fn ensure_new(cfg: &Option<String>, cred: &Option<String>, name: &str) -> Result<(), String> {
    valid_profile_name(name)?;
    if names_of(cfg, cred).iter().any(|n| n == name) {
        return Err(tr!("Profile \"{name}\" already exists", "Đã có profile tên \"{name}\""));
    }
    Ok(())
}

pub fn add_sso_profile(config_path: &Path, credentials_path: &Path, s: &SsoSpec) -> Result<(), String> {
    let url = s.start_url.trim();
    if !(url.starts_with("https://") && url.len() > 8 && !url.contains(char::is_whitespace) && single_line_ok(url)) {
        return Err(tr!("The SSO start URL must start with https:// and contain no spaces", "SSO start URL phải bắt đầu bằng https:// và không có khoảng trắng"));
    }
    if !region_ok(s.sso_region) {
        return Err(tr!("Invalid SSO region (e.g. ap-northeast-1)", "SSO region không hợp lệ (vd ap-northeast-1)"));
    }
    if s.account_id.len() != 12 || !s.account_id.chars().all(|c| c.is_ascii_digit()) {
        return Err(tr!("The account ID is exactly 12 digits", "Account ID gồm đúng 12 chữ số"));
    }
    if s.role_name.is_empty() || !s.role_name.chars().all(|c| c.is_ascii_alphanumeric() || "+=,.@_-".contains(c)) {
        return Err(tr!("Invalid role name", "Tên role không hợp lệ"));
    }
    if !s.region.is_empty() && !region_ok(s.region) {
        return Err(tr!("Invalid default region", "Region mặc định không hợp lệ"));
    }
    let (cfg, cred) = read2(config_path, credentials_path)?;
    ensure_new(&cfg, &cred, s.name)?;
    let mut block = format!(
        "[profile {}]\nsso_start_url = {url}\nsso_region = {}\nsso_account_id = {}\nsso_role_name = {}\n",
        s.name, s.sso_region, s.account_id, s.role_name
    );
    if !s.region.is_empty() {
        block.push_str(&format!("region = {}\n", s.region));
    }
    let new_cfg = append_section(cfg.as_deref().unwrap_or(""), &block);
    write_both(config_path, credentials_path, &cfg, &cred, Some(&new_cfg), None)
}

pub fn add_static_profile(
    config_path: &Path,
    credentials_path: &Path,
    name: &str,
    key_id: &str,
    secret: &str,
    region: &str,
) -> Result<(), String> {
    let (key_id, secret) = (key_id.trim(), secret.trim());
    if key_id.len() < 16 || key_id.len() > 128 || !key_id.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        return Err(tr!("Invalid access key ID (capitals and digits, like AKIA...)", "Access key ID không hợp lệ (chữ hoa và số, dạng AKIA...)"));
    }
    if secret.len() < 20 || secret.len() > 128 || !secret.chars().all(|c| c.is_ascii_alphanumeric() || "/+=".contains(c)) {
        return Err(tr!("Invalid secret access key", "Secret access key không hợp lệ"));
    }
    if !region.is_empty() && !region_ok(region) {
        return Err(tr!("Invalid region", "Region không hợp lệ"));
    }
    let (cfg, cred) = read2(config_path, credentials_path)?;
    ensure_new(&cfg, &cred, name)?;
    let new_cred = append_section(
        cred.as_deref().unwrap_or(""),
        &format!("[{name}]\naws_access_key_id = {key_id}\naws_secret_access_key = {secret}\n"),
    );
    let new_cfg = (!region.is_empty())
        .then(|| append_section(cfg.as_deref().unwrap_or(""), &format!("[profile {name}]\nregion = {region}\n")));
    write_both(config_path, credentials_path, &cfg, &cred, new_cfg.as_deref(), Some(&new_cred))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProfileKind;
    use std::os::unix::fs::PermissionsExt;

    const CFG: &str = "[default]\nregion = us-east-1\n\n[profile stock-dev]\nregion = ap-northeast-1\n\n[profile rolep]\nrole_arn = arn:r\nsource_profile = stock-dev\n\n[sso-session stock-dev]\nsso_start_url = https://x\n";
    const CRED: &str = "[stock-dev]\naws_access_key_id = AKIAAAAAAAAAAAAAAAAA\naws_secret_access_key = SECRETSECRETSECRETSECRET\n";

    fn profiles(c: &Path, k: &Path) -> Vec<crate::Profile> {
        parse_profiles(&std::fs::read_to_string(c).unwrap_or_default(), &std::fs::read_to_string(k).unwrap_or_default())
    }

    fn setup(cfg: &str, cred: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let (c, k) = (d.path().join("config"), d.path().join("credentials"));
        std::fs::write(&c, cfg).unwrap();
        if !cred.is_empty() {
            std::fs::write(&k, cred).unwrap();
            std::fs::set_permissions(&k, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        (d, c, k)
    }

    #[test]
    fn name_rules() {
        for ok in ["a", "stock-dev_1.x"] {
            assert!(valid_profile_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "default", "-x", ".x", "a b", "a]\n[b", &"x".repeat(65)] {
            assert!(valid_profile_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rename_updates_headers_and_source_profile_only() {
        let (out, ch) = rename_in_config(CFG, "stock-dev", "prod-main");
        assert!(ch);
        assert!(out.contains("[profile prod-main]\nregion = ap-northeast-1\n"));
        assert!(out.contains("source_profile = prod-main\n"));
        assert!(out.contains("[sso-session stock-dev]"), "section khác loại không được đổi");
        assert!(out.contains("[default]\nregion = us-east-1\n"));
        let (out, ch) = rename_in_credentials(CRED, "stock-dev", "prod-main");
        assert!(ch && out.starts_with("[prod-main]\n") && out.contains("SECRETSECRETSECRETSECRET"));
        let (out, ch) = rename_in_config("[profile  a  ]\r\nregion = x\r\n", "a", "b");
        assert!(ch && out == "[profile b]\r\nregion = x\r\n");
    }

    #[test]
    fn rename_profile_backs_up_and_reports_dependents() {
        let (_d, c, k) = setup(CFG, CRED);
        let r = rename_profile(&c, &k, "stock-dev", "prod-main").unwrap();
        assert_eq!(r, RenameReport { config_changed: true, credentials_changed: true, updated_dependents: vec!["rolep".into()] });
        assert!(std::fs::read_to_string(&c).unwrap().contains("[profile prod-main]"));
        assert!(std::fs::read_to_string(&k).unwrap().starts_with("[prod-main]"));
        assert_eq!(std::fs::read_to_string(backup_path(&c)).unwrap(), CFG);
        assert_eq!(std::fs::read_to_string(backup_path(&k)).unwrap(), CRED);
        assert_eq!(std::fs::metadata(&k).unwrap().permissions().mode() & 0o777, 0o600);
        let kinds: Vec<_> = profiles(&c, &k).into_iter().map(|p| (p.name, p.kind)).collect();
        assert!(kinds.contains(&("prod-main".to_string(), ProfileKind::Static)));
    }

    #[test]
    fn rename_rejects_bad_cases_without_touching_files() {
        let (_d, c, k) = setup(CFG, CRED);
        for (old, new, want) in [
            ("nope", "x", "not found"),
            ("stock-dev", "rolep", "already exists"),
            ("stock-dev", "bad name", "profile name"),
            ("default", "x", "default"),
        ] {
            let e = rename_profile(&c, &k, old, new).unwrap_err();
            assert!(e.contains(want), "{old}->{new}: {e}");
        }
        assert_eq!(std::fs::read_to_string(&c).unwrap(), CFG);
        assert!(!backup_path(&c).exists());
    }

    #[test]
    fn add_sso_profile_appends_and_parses_as_sso() {
        let (_d, c, k) = setup(CFG, "");
        let spec = SsoSpec {
            name: "corp",
            start_url: "https://corp.awsapps.com/start",
            sso_region: "ap-northeast-1",
            account_id: "123456789012",
            role_name: "Admin_Access",
            region: "ap-northeast-1",
        };
        add_sso_profile(&c, &k, &spec).unwrap();
        let t = std::fs::read_to_string(&c).unwrap();
        assert!(t.starts_with(CFG) && t.ends_with("sso_role_name = Admin_Access\nregion = ap-northeast-1\n"), "{t}");
        assert!(t.contains("\n\n[profile corp]\n"));
        assert!(!k.exists(), "SSO không tạo credentials");
        let p = profiles(&c, &k).into_iter().find(|p| p.name == "corp").unwrap();
        assert_eq!(p.kind, ProfileKind::Sso);
        assert_eq!(add_sso_profile(&c, &k, &spec).unwrap_err(), "Profile \"corp\" already exists");
    }

    #[test]
    fn add_sso_validates_every_field() {
        let (_d, c, k) = setup("", "");
        let ok = SsoSpec { name: "n", start_url: "https://a.b/start", sso_region: "us-east-1", account_id: "123456789012", role_name: "R", region: "" };
        let bad: Vec<SsoSpec> = vec![
            SsoSpec { start_url: "http://a.b", ..ok_clone(&ok) },
            SsoSpec { start_url: "https://a b", ..ok_clone(&ok) },
            SsoSpec { start_url: "https://a\nb", ..ok_clone(&ok) },
            SsoSpec { sso_region: "US East", ..ok_clone(&ok) },
            SsoSpec { account_id: "1234", ..ok_clone(&ok) },
            SsoSpec { role_name: "a b", ..ok_clone(&ok) },
            SsoSpec { region: "x y", ..ok_clone(&ok) },
        ];
        for b in &bad {
            assert!(add_sso_profile(&c, &k, b).is_err());
        }
        assert!(!c.metadata().is_ok() || std::fs::read_to_string(&c).unwrap().is_empty());
        add_sso_profile(&c, &k, &ok).unwrap();
    }

    fn ok_clone<'a>(s: &SsoSpec<'a>) -> SsoSpec<'a> {
        SsoSpec { name: s.name, start_url: s.start_url, sso_region: s.sso_region, account_id: s.account_id, role_name: s.role_name, region: s.region }
    }

    #[test]
    fn add_static_profile_writes_private_credentials_and_region() {
        let (_d, c, k) = setup(CFG, "");
        add_static_profile(&c, &k, "ci", "AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "ap-northeast-1").unwrap();
        let cred = std::fs::read_to_string(&k).unwrap();
        assert_eq!(cred, "[ci]\naws_access_key_id = AKIAIOSFODNN7EXAMPLE\naws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY\n");
        assert_eq!(std::fs::metadata(&k).unwrap().permissions().mode() & 0o777, 0o600, "credentials mới phải 0600");
        assert!(std::fs::read_to_string(&c).unwrap().ends_with("[profile ci]\nregion = ap-northeast-1\n"));
        let p = profiles(&c, &k).into_iter().find(|p| p.name == "ci").unwrap();
        assert_eq!((p.kind, p.region.as_deref()), (ProfileKind::Static, Some("ap-northeast-1")));
    }

    #[test]
    fn add_static_appends_to_existing_credentials_and_keeps_mode() {
        let (_d, c, k) = setup(CFG, CRED);
        add_static_profile(&c, &k, "ci", "AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "").unwrap();
        let cred = std::fs::read_to_string(&k).unwrap();
        assert!(cred.starts_with(CRED) && cred.contains("\n\n[ci]\n"));
        assert_eq!(std::fs::read_to_string(&c).unwrap(), CFG, "không region thì không đụng config");
        assert_eq!(std::fs::read_to_string(backup_path(&k)).unwrap(), CRED);
    }

    #[test]
    fn add_static_rejects_bad_input_and_never_echoes_the_secret() {
        let (_d, c, k) = setup(CFG, "");
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let cases = [
            ("ci", "short", secret),
            ("ci", "AKIAIOSFODNN7EXAMPLE", "has space in secret value here"),
            ("ci", "AKIAIOSFODNN7EXAMPLE", "tooShort"),
            ("stock-dev", "AKIAIOSFODNN7EXAMPLE", secret),
            ("bad name", "AKIAIOSFODNN7EXAMPLE", secret),
        ];
        for (n, id, sec) in cases {
            let e = add_static_profile(&c, &k, n, id, sec, "").unwrap_err();
            assert!(!e.contains(sec) && !e.contains(id), "{e}");
        }
        assert!(!k.exists());
    }
}

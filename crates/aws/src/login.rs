use crate::profile::{Profile, ProfileKind};
use evup_core::{run_cmd, Result};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginStatus {
    LoggedIn { identity: String },
    Expired,
    Error(String),
    Unknown,
}

pub fn interpret_sts(ok: bool, stdout: &str, stderr: &str) -> LoginStatus {
    if ok {
        let arn = serde_json::from_str::<serde_json::Value>(stdout)
            .ok()
            .and_then(|v| v.get("Arn").and_then(|a| a.as_str().map(String::from)));
        return match arn {
            Some(identity) => LoginStatus::LoggedIn { identity },
            None => LoginStatus::Error("unexpected sts output".into()),
        };
    }
    let e = stderr.to_lowercase();
    if e.contains("expired")
        || e.contains("sso session")
        || e.contains("sso token")
        || e.contains("unable to locate credentials")
        || e.contains("sso login")
        || e.contains("aws login")
        || e.contains("refresh")
    {
        LoginStatus::Expired
    } else {
        LoginStatus::Error(stderr.trim().to_string())
    }
}

pub fn check_login_with(aws_bin: &str, profile: &Profile) -> LoginStatus {
    match run_cmd(
        aws_bin,
        &["sts", "get-caller-identity", "--output", "json", "--profile", &profile.name],
        Duration::from_secs(10),
    ) {
        Ok(o) => interpret_sts(o.status_ok, &o.stdout, &o.stderr),
        Err(evup_core::Error::Timeout) => LoginStatus::Error("timeout".into()),
        Err(e) => LoginStatus::Error(e.to_string()),
    }
}

/// App mở từ Finder chỉ có PATH tối thiểu, nên tìm `aws` ở các chỗ cài phổ biến trước.
pub fn resolve_aws_bin() -> String {
    resolve_bin_in(
        "aws",
        &["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/aws-cli", "/usr/bin"],
        std::env::var("PATH").ok().as_deref(),
    )
}

pub fn resolve_bin_in(name: &str, dirs: &[&str], path_env: Option<&str>) -> String {
    let extra = path_env.unwrap_or("").split(':').filter(|d| !d.is_empty());
    for d in dirs.iter().copied().chain(extra) {
        let cand = std::path::Path::new(d).join(name);
        if cand.is_file() {
            return cand.to_string_lossy().into_owned();
        }
    }
    name.to_string()
}

pub fn check_login(profile: &Profile) -> LoginStatus {
    check_login_with(&resolve_aws_bin(), profile)
}

pub fn login_command(profile: &Profile) -> Option<Vec<String>> {
    let sub: &[&str] = match profile.kind {
        ProfileKind::Sso => &["sso", "login"],
        ProfileKind::LoginSession => &["login"],
        _ => return None,
    };
    let mut v = vec!["aws".to_string()];
    v.extend(sub.iter().map(|s| s.to_string()));
    v.push("--profile".into());
    v.push(profile.name.clone());
    Some(v)
}

/// Chạy lệnh đăng nhập và đợi xong (aws CLI tự mở trình duyệt); tối đa 5 phút.
pub fn run_login(profile: &Profile) -> Result<()> {
    run_login_with(&resolve_aws_bin(), profile)
}

pub fn run_login_with(aws_bin: &str, profile: &Profile) -> Result<()> {
    let cmd = login_command(profile)
        .ok_or_else(|| evup_core::Error::Command("profile này không hỗ trợ đăng nhập từ app".into()))?;
    let args: Vec<&str> = cmd[1..].iter().map(String::as_str).collect();
    let out = run_cmd(aws_bin, &args, Duration::from_secs(300))?;
    if out.status_ok {
        Ok(())
    } else {
        Err(evup_core::Error::Command(out.stderr.lines().next().unwrap_or("đăng nhập thất bại").to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(kind: ProfileKind) -> Profile {
        Profile { name: "x".into(), kind, region: None }
    }

    #[test]
    fn interpret_ok_json() {
        let s = interpret_sts(true, r#"{"UserId":"U","Account":"1","Arn":"arn:aws:iam::1:user/x"}"#, "");
        assert_eq!(s, LoginStatus::LoggedIn { identity: "arn:aws:iam::1:user/x".into() });
    }

    #[test]
    fn interpret_expired_variants() {
        for e in [
            "An error occurred (ExpiredToken): The security token included in the request is expired",
            "Error loading SSO Token: Token for x does not exist",
            "The SSO session associated with this profile has expired or is otherwise invalid",
            "Unable to locate credentials. You can configure credentials by running \"aws configure\".",
        ] {
            assert_eq!(interpret_sts(false, "", e), LoginStatus::Expired, "{e}");
        }
    }

    #[test]
    fn interpret_other_error() {
        assert!(matches!(interpret_sts(false, "", "AccessDenied boom"), LoginStatus::Error(m) if m == "AccessDenied boom"));
    }

    #[test]
    fn missing_aws_binary_is_error() {
        assert!(matches!(check_login_with("/nonexistent/aws", &p(ProfileKind::Static)), LoginStatus::Error(_)));
    }

    #[test]
    fn hanging_aws_is_error_not_hang() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("aws");
        std::fs::write(&bin, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = std::time::Instant::now();
        let s = check_login_with(bin.to_str().unwrap(), &p(ProfileKind::Static));
        assert!(matches!(s, LoginStatus::Error(m) if m == "timeout"));
        assert!(t.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn resolve_bin_prefers_known_dirs_then_path_then_bare_name() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(b.path().join("aws"), "").unwrap();
        let (da, db) = (a.path().to_str().unwrap(), b.path().to_str().unwrap());
        assert_eq!(resolve_bin_in("aws", &[da], Some(db)), format!("{db}/aws"));
        std::fs::write(a.path().join("aws"), "").unwrap();
        assert_eq!(resolve_bin_in("aws", &[da], Some(db)), format!("{da}/aws"));
        assert_eq!(resolve_bin_in("aws", &["/nonexistent"], None), "aws");
    }

    #[test]
    fn run_login_reports_success_and_failure() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let mk = |name: &str, body: &str| {
            let bin = d.path().join(name);
            std::fs::write(&bin, body).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            bin
        };
        let ok = mk("ok", "#!/bin/sh\nexit 0\n");
        let bad = mk("bad", "#!/bin/sh\necho 'boom' >&2\nexit 1\n");
        let p = p(ProfileKind::Sso);
        assert!(run_login_with(ok.to_str().unwrap(), &p).is_ok());
        assert!(run_login_with(bad.to_str().unwrap(), &p).unwrap_err().to_string().contains("boom"));
        assert!(run_login_with(ok.to_str().unwrap(), &super::tests::p(ProfileKind::Static)).is_err());
    }

    #[test]
    fn login_commands() {
        assert_eq!(login_command(&p(ProfileKind::Sso)).unwrap(), ["aws", "sso", "login", "--profile", "x"]);
        assert_eq!(login_command(&p(ProfileKind::LoginSession)).unwrap(), ["aws", "login", "--profile", "x"]);
        assert!(login_command(&p(ProfileKind::Static)).is_none());
        assert!(login_command(&p(ProfileKind::Role)).is_none());
    }
}

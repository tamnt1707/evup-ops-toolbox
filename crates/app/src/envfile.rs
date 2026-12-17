use evup_core::{atomic_write, Result};
use std::path::Path;

/// Quote kiểu sh: 'a'\''b'.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn render_env(profile: &str) -> String {
    format!("export AWS_PROFILE={}\n", sh_quote(profile))
}

pub fn write_env(path: &Path, profile: &str) -> Result<()> {
    atomic_write(path, &render_env(profile))
}

/// Đọc lại profile đã chọn từ file env (None nếu thiếu/không đọc được).
pub fn read_env(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().find(|l| l.starts_with("export AWS_PROFILE="))?;
    let v = line.trim_start_matches("export AWS_PROFILE=");
    let inner = v.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(inner.replace("'\\''", "'"))
}

pub fn source_hint(path: &Path) -> String {
    let p = path.display();
    format!("[ -f \"{p}\" ] && source \"{p}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_simple() {
        assert_eq!(render_env("stock-dev"), "export AWS_PROFILE='stock-dev'\n");
    }

    #[test]
    fn quotes_are_shell_safe() {
        for name in ["it's a 'name'", "with space", "$(touch x)"] {
            let script = format!("{}printf %s \"$AWS_PROFILE\"", render_env(name));
            let o = std::process::Command::new("sh").arg("-c").arg(script).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&o.stdout), name);
        }
    }

    #[test]
    fn write_then_read_roundtrip_creates_parent() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x/y/env");
        write_env(&p, "it's").unwrap();
        assert_eq!(read_env(&p).as_deref(), Some("it's"));
        assert_eq!(read_env(&d.path().join("none")), None);
    }

    #[test]
    fn hint_mentions_path() {
        assert!(source_hint(Path::new("/h/.config/evup-devops/env")).contains("source \"/h/.config/evup-devops/env\""));
    }
}

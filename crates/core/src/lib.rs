//! Shared types: errors, external commands with timeouts, atomic file writes.
pub mod i18n;

use std::path::Path;
use std::time::Duration;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Parse(String),
    Command(String),
    Timeout,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io: {e}"),
            Error::Parse(s) => write!(f, "parse: {s}"),
            Error::Command(s) => write!(f, "{s}"),
            Error::Timeout => write!(f, "timeout"),
        }
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

/// Look for a program in the given directories, then in PATH; return the bare name if not found.
pub fn resolve_bin_in(name: &str, dirs: &[&str], path_env: Option<&str>) -> String {
    let extra = path_env.unwrap_or("").split(':').filter(|d| !d.is_empty());
    for d in dirs.iter().copied().chain(extra) {
        let cand = Path::new(d).join(name);
        if cand.is_file() {
            return cand.to_string_lossy().into_owned();
        }
    }
    name.to_string()
}

pub struct CmdOutput {
    pub status_ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// PATH for child processes. Apps launched from Finder lack /opt/homebrew/bin, while kubectl runs `aws`
/// (EKS exec plugin) and aws runs session-manager-plugin through PATH.
pub fn tool_path() -> String {
    let rest = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    format!("/opt/homebrew/bin:/usr/local/bin:/usr/local/aws-cli:/usr/local/sessionmanagerplugin/bin:{rest}")
}

pub fn run_cmd(program: &str, args: &[&str], timeout: Duration) -> Result<CmdOutput> {
    run_with(program, args, timeout, &[], None, None)
}

/// Called with each output line (stdout and stderr) while the command is still running.
pub type OnLine = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// `run_cmd` with extra environment variables (which may override PATH), a working directory and live output.
pub fn run_with(
    program: &str,
    args: &[&str],
    timeout: Duration,
    envs: &[(&str, &str)],
    cwd: Option<&Path>,
    on_line: Option<OnLine>,
) -> Result<CmdOutput> {
    use std::io::{BufRead, BufReader, Read};
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let mut command = Command::new(program);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    let mut child = command
        .args(args)
        .env("PATH", tool_path())
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Command(format!("{program}: {e}")))?;

    fn drain<R: Read + Send + 'static>(r: Option<R>, on_line: Option<OnLine>) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut out = String::new();
            let Some(r) = r else { return out };
            let mut reader = BufReader::new(r);
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let text = String::from_utf8_lossy(&line);
                if let Some(f) = &on_line {
                    f(text.trim_end());
                }
                out.push_str(&text);
                line.clear();
            }
            out
        })
    }
    let out_h = drain(child.stdout.take(), on_line.clone());
    let err_h = drain(child.stderr.take(), on_line);

    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Timeout);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok(CmdOutput {
        status_ok: status.success(),
        stdout: out_h.join().unwrap_or_default(),
        stderr: err_h.join().unwrap_or_default(),
    })
}

/// Write a temp file in the same directory and rename it; create parent directories if needed.
/// Follows symlinks (writes the real file) and keeps the old file mode (default 0600).
pub fn atomic_write(path: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let target = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(_) => path.to_path_buf(),
    };
    if let Some(p) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(p)?;
    }
    let mode = std::fs::metadata(&target)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(0o600);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(format!(".ops-tmp-{}-{nanos}", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        // umask may have removed bits at creation; restore the original mode.
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        std::fs::rename(&tmp, &target)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(Error::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_cmd_captures_stdout() {
        let o = run_cmd("echo", &["hi"], Duration::from_secs(5)).unwrap();
        assert!(o.status_ok);
        assert_eq!(o.stdout.trim(), "hi");
    }

    #[test]
    fn run_cmd_times_out() {
        let r = run_cmd("sleep", &["5"], Duration::from_millis(200));
        assert!(matches!(r, Err(Error::Timeout)));
    }

    #[test]
    fn run_cmd_gives_children_a_path_with_homebrew() {
        let o = run_cmd("sh", &["-c", "echo $PATH"], Duration::from_secs(5)).unwrap();
        assert!(o.stdout.starts_with("/opt/homebrew/bin:/usr/local/bin"), "{}", o.stdout);
    }

    #[test]
    fn run_cmd_missing_program_is_error() {
        assert!(run_cmd("/nonexistent/prog", &[], Duration::from_secs(1)).is_err());
    }

    #[test]
    fn atomic_write_creates_parent_and_replaces() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a/b/file");
        atomic_write(&p, "one").unwrap();
        atomic_write(&p, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
    }

    #[test]
    fn atomic_write_keeps_mode_and_follows_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real");
        std::fs::write(&real, "old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        atomic_write(&link, "new").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn atomic_write_new_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n");
        atomic_write(&p, "x").unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

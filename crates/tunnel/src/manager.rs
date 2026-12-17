use crate::spec::{build_args, port_in_use, TunnelSpec};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelStatus {
    Stopped,
    Starting,
    Running,
    Failed(String),
}

/// Gọi mỗi khi trạng thái một tunnel đổi: (id, trạng thái mới).
pub type Notify = Arc<dyn Fn(&str, &TunnelStatus) + Send + Sync>;

struct Entry {
    child: Arc<Mutex<Child>>,
    status: TunnelStatus,
    stopping: bool,
    last_err: String,
    gen: u64,
}

pub struct TunnelManager {
    bin: String,
    notify: Notify,
    inner: Arc<Mutex<HashMap<String, Entry>>>,
    gen: Arc<Mutex<u64>>,
}

/// Tìm `kubectl` ở các chỗ cài phổ biến (app mở từ Finder có PATH tối thiểu).
pub fn resolve_kubectl() -> String {
    ops_aws::resolve_bin_in(
        "kubectl",
        &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"],
        std::env::var("PATH").ok().as_deref(),
    )
}

/// PATH cho tiến trình con: kubectl gọi plugin `aws eks get-token` nên cần thấy `aws`.
fn child_path() -> String {
    let mut parts: Vec<String> = vec!["/opt/homebrew/bin".into(), "/usr/local/bin".into()];
    let aws = ops_aws::resolve_aws_bin();
    if let Some(dir) = std::path::Path::new(&aws).parent().and_then(|d| d.to_str()).filter(|d| !d.is_empty()) {
        parts.push(dir.to_string());
    }
    parts.push(std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()));
    parts.join(":")
}

impl TunnelManager {
    pub fn new(bin: String, notify: Notify) -> Self {
        TunnelManager { bin, notify, inner: Arc::new(Mutex::new(HashMap::new())), gen: Arc::new(Mutex::new(0)) }
    }

    pub fn status(&self, id: &str) -> TunnelStatus {
        self.inner.lock().unwrap().get(id).map(|e| e.status.clone()).unwrap_or(TunnelStatus::Stopped)
    }

    pub fn is_active(&self, id: &str) -> bool {
        matches!(self.status(id), TunnelStatus::Starting | TunnelStatus::Running)
    }

    pub fn start(&self, spec: &TunnelSpec) -> Result<(), String> {
        if self.is_active(&spec.id) {
            return Ok(());
        }
        if port_in_use(spec.local_port) {
            return Err(format!("Cổng {} đang bận, hãy đổi cổng local", spec.local_port));
        }
        let mut child = Command::new(&self.bin)
            .args(build_args(spec))
            .env("PATH", child_path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("không chạy được kubectl: {e}"))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let child = Arc::new(Mutex::new(child));
        let gen = {
            let mut g = self.gen.lock().unwrap();
            *g += 1;
            *g
        };
        self.inner.lock().unwrap().insert(
            spec.id.clone(),
            Entry { child: child.clone(), status: TunnelStatus::Starting, stopping: false, last_err: String::new(), gen },
        );
        (self.notify)(&spec.id, &TunnelStatus::Starting);

        let set = {
            let (inner, notify, id) = (self.inner.clone(), self.notify.clone(), spec.id.clone());
            move |f: &dyn Fn(&mut Entry) -> Option<TunnelStatus>| {
                let ev = {
                    let mut m = inner.lock().unwrap();
                    match m.get_mut(&id) {
                        Some(e) if e.gen == gen => f(e),
                        _ => None,
                    }
                };
                if let Some(st) = ev {
                    notify(&id, &st);
                }
            }
        };
        if let Some(out) = stdout {
            let set = set.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if line.starts_with("Forwarding from") {
                        set(&|e| {
                            (e.status == TunnelStatus::Starting).then(|| {
                                e.status = TunnelStatus::Running;
                                TunnelStatus::Running
                            })
                        });
                    }
                }
            });
        }
        if let Some(err) = stderr {
            let set = set.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    let l = line.trim().to_string();
                    if !l.is_empty() {
                        set(&|e| {
                            e.last_err = l.clone();
                            None
                        });
                    }
                }
            });
        }
        std::thread::spawn(move || loop {
            let exited = child.lock().unwrap().try_wait();
            match exited {
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Ok(Some(code)) => {
                    // Cho luồng stderr kịp đọc dòng lỗi cuối.
                    std::thread::sleep(Duration::from_millis(150));
                    set(&|e| {
                        e.status = if e.stopping {
                            TunnelStatus::Stopped
                        } else if e.last_err.is_empty() {
                            TunnelStatus::Failed(format!("kubectl thoát ({code})"))
                        } else {
                            TunnelStatus::Failed(e.last_err.clone())
                        };
                        Some(e.status.clone())
                    });
                    break;
                }
                Err(_) => break,
            }
        });
        Ok(())
    }

    pub fn stop(&self, id: &str) {
        let child = {
            let mut m = self.inner.lock().unwrap();
            match m.get_mut(id) {
                Some(e) if matches!(e.status, TunnelStatus::Starting | TunnelStatus::Running) => {
                    e.stopping = true;
                    e.status = TunnelStatus::Stopped;
                    Some(e.child.clone())
                }
                _ => None,
            }
        };
        if let Some(c) = child {
            let _ = c.lock().unwrap().kill();
            (self.notify)(id, &TunnelStatus::Stopped);
        }
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = self.inner.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.stop(&id);
        }
    }
}

impl Drop for TunnelManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::Kind;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    fn script(d: &std::path::Path, name: &str, body: &str) -> String {
        let p = d.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port()
    }

    fn spec(port: u16) -> TunnelSpec {
        TunnelSpec {
            id: "t1".into(),
            name: "db".into(),
            context: None,
            namespace: "app".into(),
            kind: Kind::Svc,
            resource: "postgres".into(),
            local_port: port,
            remote_port: 5432,
        }
    }

    fn wait_for(m: &TunnelManager, want: impl Fn(&TunnelStatus) -> bool) -> TunnelStatus {
        let t = Instant::now();
        loop {
            let s = m.status("t1");
            if want(&s) || t.elapsed() > Duration::from_secs(5) {
                return s;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn mgr(bin: String) -> (TunnelManager, Arc<Mutex<Vec<TunnelStatus>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e2 = events.clone();
        (TunnelManager::new(bin, Arc::new(move |_, s| e2.lock().unwrap().push(s.clone()))), events)
    }

    #[test]
    fn starts_becomes_running_then_stop_kills_it() {
        let d = tempfile::tempdir().unwrap();
        let args_file = d.path().join("args");
        let bin = script(d.path(), "kubectl", &format!("echo \"$@\" > {}\necho 'Forwarding from 127.0.0.1:1 -> 2'\nsleep 30", args_file.display()));
        let (m, events) = mgr(bin);
        let port = free_port();
        m.start(&spec(port)).unwrap();
        assert_eq!(wait_for(&m, |s| *s == TunnelStatus::Running), TunnelStatus::Running);
        assert_eq!(
            std::fs::read_to_string(&args_file).unwrap().trim(),
            format!("port-forward --address 127.0.0.1 -n app svc/postgres {port}:5432")
        );
        m.stop("t1");
        assert_eq!(m.status("t1"), TunnelStatus::Stopped);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(m.status("t1"), TunnelStatus::Stopped, "dừng chủ động không bị coi là lỗi");
        let ev = events.lock().unwrap().clone();
        assert!(ev.contains(&TunnelStatus::Starting) && ev.contains(&TunnelStatus::Running));
        assert!(!ev.iter().any(|s| matches!(s, TunnelStatus::Failed(_))));
    }

    #[test]
    fn process_that_exits_with_error_is_failed_with_last_stderr_line() {
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "kubectl", "echo 'error: services \"postgres\" not found' >&2\nexit 1");
        let (m, _) = mgr(bin);
        m.start(&spec(free_port())).unwrap();
        let s = wait_for(&m, |s| matches!(s, TunnelStatus::Failed(_)));
        assert!(matches!(&s, TunnelStatus::Failed(m) if m.contains("not found")), "{s:?}");
        // Sau lỗi có thể start lại.
        assert!(!m.is_active("t1"));
    }

    #[test]
    fn busy_port_is_rejected_without_spawning() {
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("ran");
        let bin = script(d.path(), "kubectl", &format!("touch {}", marker.display()));
        let (m, _) = mgr(bin);
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let err = m.start(&spec(port)).unwrap_err();
        assert!(err.contains("đang bận") && err.contains(&port.to_string()));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!marker.exists());
    }

    #[test]
    fn missing_kubectl_is_error_and_start_is_idempotent() {
        let (m, _) = mgr("/nonexistent/kubectl".into());
        assert!(m.start(&spec(free_port())).unwrap_err().contains("kubectl"));
        let d = tempfile::tempdir().unwrap();
        let bin = script(d.path(), "kubectl", "echo 'Forwarding from x'\nsleep 30");
        let (m, events) = mgr(bin);
        let p = free_port();
        m.start(&spec(p)).unwrap();
        m.start(&spec(p)).unwrap(); // lần hai không sinh thêm tiến trình
        wait_for(&m, |s| *s == TunnelStatus::Running);
        assert_eq!(events.lock().unwrap().iter().filter(|s| **s == TunnelStatus::Starting).count(), 1);
        m.stop_all();
        assert_eq!(m.status("t1"), TunnelStatus::Stopped);
    }
}

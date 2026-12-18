use ops_core::tr;
use crate::spec::{build_command, port_in_use, Program, TunnelSpec, SPAWN_LOCK};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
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

/// Called whenever a tunnel changes status: (id, new status).
pub type Notify = Arc<dyn Fn(&str, &TunnelStatus) + Send + Sync>;

/// The process behind a tunnel: one we started, or one left over from an earlier run of the app.
#[derive(Clone)]
enum Proc {
    Child(Arc<Mutex<Child>>),
    /// Process id, which is also its process group.
    Adopted(libc::pid_t),
}

struct Entry {
    proc: Proc,
    status: TunnelStatus,
    stopping: bool,
    last_err: String,
    gen: u64,
}

pub struct TunnelManager {
    bins: Bins,
    notify: Notify,
    inner: Arc<Mutex<HashMap<String, Entry>>>,
    gen: Arc<Mutex<u64>>,
}

/// External programs required.
#[derive(Debug, Clone)]
pub struct Bins {
    pub kubectl: String,
    pub aws: String,
    /// Plugin required by `aws ssm start-session`.
    pub ssm_plugin: String,
}

impl Bins {
    pub fn detect() -> Bins {
        let dirs = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/sessionmanagerplugin/bin", "/usr/bin"];
        Bins {
            kubectl: ops_k8s::resolve_kubectl(),
            aws: ops_aws::resolve_aws_bin(),
            ssm_plugin: ops_core::resolve_bin_in("session-manager-plugin", &dirs, std::env::var("PATH").ok().as_deref()),
        }
    }
}

const PLUGIN_INSTALL: &str = if cfg!(target_os = "macos") {
    "brew install --cask session-manager-plugin"
} else {
    "https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-install-plugin.html"
};

/// PATH for child processes: kubectl runs `aws eks get-token`, so `aws` must be visible.
fn child_path() -> String {
    ops_core::tool_path()
}

impl TunnelManager {
    pub fn new(bins: Bins, notify: Notify) -> Self {
        TunnelManager { bins, notify, inner: Arc::new(Mutex::new(HashMap::new())), gen: Arc::new(Mutex::new(0)) }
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
            return Err(tr!("Port {} is in use, pick another local port", "Cổng {} đang bận, hãy đổi cổng local", spec.local_port));
        }
        let (program, args) = build_command(spec);
        let bin = match program {
            Program::Kubectl => &self.bins.kubectl,
            Program::Aws => {
                if !std::path::Path::new(&self.bins.ssm_plugin).is_file() {
                    return Err(tr!("session-manager-plugin is missing. Install it: {}", "Chưa cài session-manager-plugin. Cài bằng: {}", PLUGIN_INSTALL));
                }
                &self.bins.aws
            }
        };
        let spawn_guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let child = Command::new(bin)
            .args(args)
            .env("PATH", child_path())
            // Own process group: `aws ssm` spawns a child that holds the port, so the whole group must be killed.
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| tr!("could not run {bin}: {e}", "không chạy được {bin}: {e}"));
        drop(spawn_guard);
        let mut child = child?;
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
            Entry { proc: Proc::Child(child.clone()), status: TunnelStatus::Starting, stopping: false, last_err: String::new(), gen },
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
                    // kubectl: "Forwarding from ..."; session-manager-plugin: "Waiting for connections..."
                    if line.starts_with("Forwarding from") || line.contains("Waiting for connections") {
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
                    // Give the stderr thread time to read the last error line.
                    std::thread::sleep(Duration::from_millis(150));
                    set(&|e| {
                        e.status = if e.stopping {
                            TunnelStatus::Stopped
                        } else if e.last_err.is_empty() {
                            TunnelStatus::Failed(tr!("the process exited ({code})", "tiến trình đã thoát ({code})"))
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

    /// Take over tunnels that are still running after an earlier run of the app ended,
    /// so they show as running and can be stopped.
    pub fn adopt(&self, specs: &[TunnelSpec]) {
        let idle: Vec<&TunnelSpec> = specs.iter().filter(|s| !self.is_active(&s.id)).collect();
        if idle.is_empty() {
            return;
        }
        let Ok(ps) = ops_core::run_cmd("/bin/ps", &["axww", "-o", "pid=,ppid=,pgid=,command="], Duration::from_secs(5)) else {
            return;
        };
        for spec in idle {
            if let Some(pid) = find_orphan(&ps.stdout, spec) {
                self.watch_adopted(&spec.id, pid);
            }
        }
    }

    fn watch_adopted(&self, id: &str, pid: libc::pid_t) {
        let gen = {
            let mut g = self.gen.lock().unwrap();
            *g += 1;
            *g
        };
        self.inner.lock().unwrap().insert(
            id.to_string(),
            Entry { proc: Proc::Adopted(pid), status: TunnelStatus::Running, stopping: false, last_err: String::new(), gen },
        );
        (self.notify)(id, &TunnelStatus::Running);
        let (inner, notify, id) = (self.inner.clone(), self.notify.clone(), id.to_string());
        std::thread::spawn(move || {
            // Signal 0 only asks whether the process still exists.
            while unsafe { libc::kill(pid, 0) } == 0 {
                std::thread::sleep(Duration::from_millis(500));
            }
            let ended = match inner.lock().unwrap().get_mut(&id) {
                Some(e) if e.gen == gen && e.status == TunnelStatus::Running => {
                    e.status = TunnelStatus::Stopped;
                    true
                }
                _ => false,
            };
            if ended {
                notify(&id, &TunnelStatus::Stopped);
            }
        });
    }

    pub fn stop(&self, id: &str) {
        let proc = {
            let mut m = self.inner.lock().unwrap();
            match m.get_mut(id) {
                Some(e) if matches!(e.status, TunnelStatus::Starting | TunnelStatus::Running) => {
                    e.stopping = true;
                    e.status = TunnelStatus::Stopped;
                    Some(e.proc.clone())
                }
                _ => None,
            }
        };
        if let Some(p) = proc {
            match p {
                Proc::Child(c) => kill_group(&c),
                Proc::Adopted(pid) => unsafe {
                    libc::killpg(pid, libc::SIGTERM);
                },
            }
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

/// A process in `ps` output running exactly this tunnel's command, whose parent is gone (re-parented
/// to init, or to a `systemd` user manager on Linux) and which leads its own group, as the app starts them. A tunnel run from a terminal does not match.
fn find_orphan(ps: &str, spec: &TunnelSpec) -> Option<libc::pid_t> {
    let (program, args) = build_command(spec);
    let program = match program {
        Program::Kubectl => "kubectl",
        Program::Aws => "aws",
    };
    let tail = format!(" {}", args.join(" "));
    let reapers: Vec<libc::pid_t> = ps
        .lines()
        .filter(|l| l.split_whitespace().nth(3).is_some_and(|c| c.ends_with("systemd")))
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect();
    ps.lines().find_map(|line| {
        let mut rest = line.trim_start();
        let mut field = || {
            let (value, after) = rest.split_once(char::is_whitespace)?;
            rest = after.trim_start();
            value.parse::<libc::pid_t>().ok()
        };
        let (pid, ppid, pgid) = (field()?, field()?, field()?);
        let head = rest.trim_end().strip_suffix(&tail)?;
        ((ppid == 1 || reapers.contains(&ppid)) && pgid == pid && head.ends_with(program)).then_some(pid)
    })
}

/// SIGTERM the whole process group, then SIGKILL the main process to make sure it exits.
fn kill_group(child: &Arc<Mutex<Child>>) {
    let mut c = child.lock().unwrap();
    unsafe {
        libc::killpg(c.id() as libc::pid_t, libc::SIGTERM);
    }
    let _ = c.kill();
}

impl Drop for TunnelManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::tests::{spec as kube_spec, ssm as ssm_spec, unique_port};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    fn script(d: &std::path::Path, name: &str, body: &str) -> String {
        let p = d.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn free_port() -> u16 {
        unique_port()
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

    fn bins(kubectl: &str, aws: &str, plugin: &str) -> Bins {
        Bins { kubectl: kubectl.into(), aws: aws.into(), ssm_plugin: plugin.into() }
    }

    fn mgr(b: Bins) -> (TunnelManager, Arc<Mutex<Vec<TunnelStatus>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e2 = events.clone();
        (TunnelManager::new(b, Arc::new(move |_, s| e2.lock().unwrap().push(s.clone()))), events)
    }

    fn with_id(mut s: TunnelSpec, id: &str, port: u16) -> TunnelSpec {
        s.id = id.into();
        s.local_port = port;
        s
    }

    #[test]
    fn kube_starts_becomes_running_then_stop_kills_it() {
        let d = tempfile::tempdir().unwrap();
        let args_file = d.path().join("args");
        let k = script(d.path(), "kubectl", &format!("echo \"$@\" > {}\necho 'Forwarding from 127.0.0.1:1 -> 2'\nsleep 30", args_file.display()));
        let (m, events) = mgr(bins(&k, "aws", "plugin"));
        let port = free_port();
        m.start(&with_id(kube_spec("t1", "db", port), "t1", port)).unwrap();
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
    fn ssm_needs_plugin_then_runs_aws_with_expected_args_and_kills_grandchildren() {
        let d = tempfile::tempdir().unwrap();
        let port = free_port();
        let args_file = d.path().join("args");
        let pid_file = d.path().join("childpid");
        // Fake `aws`: spawns a child (like session-manager-plugin) and then prints the ready line.
        let aws = script(
            d.path(),
            "aws",
            &format!(
                "echo \"$@\" > {}\n(sleep 60 & echo $! > {}; wait) &\nsleep 0.2\necho 'Port {port} opened for sessionId abc.'\necho 'Waiting for connections...'\nwait",
                args_file.display(), pid_file.display()
            ),
        );
        let missing = d.path().join("no-plugin").to_string_lossy().into_owned();
        let (m, _) = mgr(bins("kubectl", &aws, &missing));
        let spec = with_id(ssm_spec("t1", "rds", port), "t1", port);
        assert!(m.start(&spec).unwrap_err().contains("session-manager-plugin"));
        assert_eq!(m.status("t1"), TunnelStatus::Stopped);

        let plugin = script(d.path(), "session-manager-plugin", "exit 0");
        let (m, _) = mgr(bins("kubectl", &aws, &plugin));
        m.start(&spec).unwrap();
        assert_eq!(wait_for(&m, |s| *s == TunnelStatus::Running), TunnelStatus::Running);
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("ssm start-session --profile stock-dev-oauth --region ap-northeast-1 --target i-0abc123"), "{args}");
        assert!(args.contains(&format!("portNumber=5432,localPortNumber={port}")), "{args}");

        let child: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert_eq!(unsafe { libc::kill(child, 0) }, 0, "tiến trình con phải đang chạy");
        m.stop("t1");
        std::thread::sleep(Duration::from_millis(500));
        assert_ne!(unsafe { libc::kill(child, 0) }, 0, "dừng tunnel phải kill cả tiến trình con");
    }

    #[test]
    fn process_that_exits_with_error_is_failed_with_last_stderr_line() {
        let d = tempfile::tempdir().unwrap();
        let k = script(d.path(), "kubectl", "echo 'error: services \"postgres\" not found' >&2\nexit 1");
        let (m, _) = mgr(bins(&k, "aws", "plugin"));
        let port = free_port();
        m.start(&with_id(kube_spec("t1", "db", port), "t1", port)).unwrap();
        let s = wait_for(&m, |s| matches!(s, TunnelStatus::Failed(_)));
        assert!(matches!(&s, TunnelStatus::Failed(m) if m.contains("not found")), "{s:?}");
        assert!(!m.is_active("t1"));
    }

    #[test]
    fn finds_only_orphans_running_the_same_command() {
        let spec = with_id(ssm_spec("t1", "rds", 15432), "t1", 15432);
        let args = build_command(&spec).1.join(" ");
        let line = |pid: u32, ppid: u32, pgid: u32, bin: &str| format!("{pid:>5} {ppid:>5} {pgid:>5} {bin} {args}\n");
        assert_eq!(find_orphan(&line(30, 1, 30, "/usr/local/bin/aws"), &spec), Some(30));
        let under_systemd = format!("   7     1     7 /usr/lib/systemd/systemd --user\n{}", line(30, 7, 30, "/usr/bin/aws"));
        assert_eq!(find_orphan(&under_systemd, &spec), Some(30));
        // still owned by a shell, part of another group, another program, or another port
        assert_eq!(find_orphan(&line(30, 7, 30, "/usr/local/bin/aws"), &spec), None);
        assert_eq!(find_orphan(&line(30, 1, 9, "/usr/local/bin/aws"), &spec), None);
        assert_eq!(find_orphan(&line(30, 1, 30, "/bin/echo"), &spec), None);
        let other = with_id(ssm_spec("t1", "rds", 1543), "t1", 1543);
        assert_eq!(find_orphan(&line(30, 1, 30, "/usr/local/bin/aws"), &other), None);
    }

    #[test]
    fn takes_over_a_tunnel_left_running_and_can_stop_it() {
        let d = tempfile::tempdir().unwrap();
        let k = script(d.path(), "kubectl", "sleep 30");
        let port = free_port();
        let spec = with_id(kube_spec("t1", "db", port), "t1", port);
        // Start it in its own group from a shell that exits at once, leaving an orphan.
        let guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ok = std::process::Command::new("/bin/bash")
            .args(["-c", "set -m; \"$0\" \"$@\" >/dev/null 2>&1 &", &k])
            .args(build_command(&spec).1)
            .status()
            .unwrap();
        drop(guard);
        assert!(ok.success());
        std::thread::sleep(Duration::from_millis(300));

        let (m, _) = mgr(bins(&k, "aws", "plugin"));
        m.adopt(std::slice::from_ref(&spec));
        assert_eq!(m.status("t1"), TunnelStatus::Running);
        let Proc::Adopted(pid) = m.inner.lock().unwrap()["t1"].proc.clone() else { panic!("not adopted") };
        m.stop("t1");
        std::thread::sleep(Duration::from_millis(500));
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "stopping must kill the adopted process");
        assert_eq!(m.status("t1"), TunnelStatus::Stopped);
    }

    #[test]
    fn busy_port_is_rejected_without_spawning() {
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("ran");
        let k = script(d.path(), "kubectl", &format!("touch {}", marker.display()));
        let (m, _) = mgr(bins(&k, "aws", "plugin"));
        let port = free_port();
        let _l = crate::spec::bind_local(port).unwrap();
        let err = m.start(&with_id(kube_spec("t1", "db", port), "t1", port)).unwrap_err();
        assert!(err.contains("in use") && err.contains(&port.to_string()));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!marker.exists());
    }

    #[test]
    fn missing_binary_is_error_and_start_is_idempotent() {
        let (m, _) = mgr(bins("/nonexistent/kubectl", "aws", "plugin"));
        let p = free_port();
        assert!(m.start(&with_id(kube_spec("t1", "db", p), "t1", p)).unwrap_err().contains("kubectl"));
        let d = tempfile::tempdir().unwrap();
        let k = script(d.path(), "kubectl", "echo 'Forwarding from x'\nsleep 30");
        let (m, events) = mgr(bins(&k, "aws", "plugin"));
        let p = free_port();
        let s = with_id(kube_spec("t1", "db", p), "t1", p);
        m.start(&s).unwrap();
        m.start(&s).unwrap();
        wait_for(&m, |s| *s == TunnelStatus::Running);
        assert_eq!(events.lock().unwrap().iter().filter(|s| **s == TunnelStatus::Starting).count(), 1);
        m.stop_all();
        assert_eq!(m.status("t1"), TunnelStatus::Stopped);
    }
}

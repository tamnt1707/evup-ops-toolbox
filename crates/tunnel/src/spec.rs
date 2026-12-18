use ops_core::tr;
use ops_core::{atomic_write, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Svc,
    Pod,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Svc => "svc",
            Kind::Pod => "pod",
        }
    }
}

/// Tunnel target: kubectl port-forward, or AWS SSM to a host through a bastion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    Kube {
        /// None = kubectl's current context.
        context: Option<String>,
        namespace: String,
        kind: Kind,
        resource: String,
    },
    Ssm {
        profile: String,
        region: String,
        /// EC2 instance used as the bastion (e.g. i-0abc...).
        instance_id: String,
        /// Instance display name (cosmetic).
        #[serde(default)]
        instance_name: String,
        /// Target host as seen from the bastion (e.g. an RDS endpoint).
        host: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelSpec {
    pub id: String,
    pub name: String,
    pub target: Target,
    pub local_port: u16,
    pub remote_port: u16,
}

impl TunnelSpec {
    pub fn is_ssm(&self) -> bool {
        matches!(self.target, Target::Ssm { .. })
    }
}

pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("t{nanos:x}{:x}", N.fetch_add(1, Ordering::Relaxed))
}

/// Parse a port typed by the user, with a readable error.
pub fn parse_port(s: &str, field: &str) -> std::result::Result<u16, String> {
    let t = s.trim();
    match t.parse::<u32>() {
        Ok(p) if (1..=65535).contains(&p) => Ok(p as u16),
        _ => Err(tr!("{field} must be a number from 1 to 65535", "{field} phải là số từ 1 đến 65535")),
    }
}

fn kube_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && !s.starts_with(['-', '.'])
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

fn host_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && !s.starts_with(['-', '.'])
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

fn plain_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-@+".contains(c))
}

fn instance_ok(s: &str) -> bool {
    let rest = s.strip_prefix("i-").or_else(|| s.strip_prefix("mi-"));
    rest.is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Validate a tunnel against the other tunnels (itself excluded).
pub fn validate(spec: &TunnelSpec, others: &[TunnelSpec]) -> std::result::Result<(), String> {
    if spec.name.trim().is_empty() {
        return Err(tr!("The name cannot be empty", "Tên không được để trống"));
    }
    match &spec.target {
        Target::Kube { context, namespace, resource, .. } => {
            if let Some(c) = context {
                if c.is_empty() || c.starts_with('-') {
                    return Err(tr!("Invalid context", "Context không hợp lệ"));
                }
            }
            if !kube_name_ok(namespace) {
                return Err(tr!("Invalid namespace (letters, digits, '-' and '.' only)", "Namespace không hợp lệ (chỉ chữ, số, '-' và '.')"));
            }
            if !kube_name_ok(resource) {
                return Err(tr!("Invalid resource name (letters, digits, '-' and '.' only)", "Tên tài nguyên không hợp lệ (chỉ chữ, số, '-' và '.')"));
            }
        }
        Target::Ssm { profile, region, instance_id, host, .. } => {
            if !plain_ok(profile) {
                return Err(tr!("Choose an AWS profile", "Hãy chọn AWS profile"));
            }
            if region.is_empty() || !region.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
                return Err(tr!("Invalid region (e.g. ap-northeast-1)", "Region không hợp lệ (vd ap-northeast-1)"));
            }
            if !instance_ok(instance_id) {
                return Err(tr!("Invalid instance ID (like i-0abc123)", "Instance ID không hợp lệ (dạng i-0abc123)"));
            }
            if !host_ok(host) {
                return Err(tr!("Invalid target host (letters, digits, '-' and '.' only)", "Host đích không hợp lệ (chỉ chữ, số, '-' và '.')"));
            }
        }
    }
    if spec.local_port < 1024 {
        return Err(tr!("The local port must be 1024 or higher (lower ports need root)", "Cổng local phải từ 1024 trở lên (cổng nhỏ hơn cần quyền root)"));
    }
    if spec.remote_port == 0 {
        return Err(tr!("The remote port must be from 1 to 65535", "Cổng đích phải từ 1 đến 65535"));
    }
    for o in others {
        if o.name.trim().eq_ignore_ascii_case(spec.name.trim()) {
            return Err(tr!("A tunnel named \"{}\" already exists", "Đã có tunnel tên \"{}\"", o.name));
        }
        if o.local_port == spec.local_port {
            return Err(tr!("Local port {} is already used by tunnel \"{}\"", "Cổng local {} đã dùng bởi tunnel \"{}\"", spec.local_port, o.name));
        }
    }
    Ok(())
}

/// Program to run and its arguments. Kube tunnels listen on 127.0.0.1 only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Kubectl,
    Aws,
}

pub fn build_command(spec: &TunnelSpec) -> (Program, Vec<String>) {
    match &spec.target {
        Target::Kube { context, namespace, kind, resource } => {
            let mut a = vec!["port-forward".to_string(), "--address".into(), "127.0.0.1".into()];
            if let Some(c) = context {
                a.push("--context".into());
                a.push(c.clone());
            }
            a.push("-n".into());
            a.push(namespace.clone());
            a.push(format!("{}/{}", kind.as_str(), resource));
            a.push(format!("{}:{}", spec.local_port, spec.remote_port));
            (Program::Kubectl, a)
        }
        Target::Ssm { profile, region, instance_id, host, .. } => (
            Program::Aws,
            vec![
                "ssm".into(),
                "start-session".into(),
                "--profile".into(),
                profile.clone(),
                "--region".into(),
                region.clone(),
                "--target".into(),
                instance_id.clone(),
                "--document-name".into(),
                "AWS-StartPortForwardingSessionToRemoteHost".into(),
                "--parameters".into(),
                format!("host={host},portNumber={},localPortNumber={}", spec.remote_port, spec.local_port),
            ],
        ),
    }
}

/// Shared lock for "create socket" and "spawn child process".
///
/// On macOS std sets close-on-exec *after* creating a socket. If another thread spawns at that moment,
/// the child inherits the socket and keeps the port busy. Every probe bind and every spawn takes this lock.
pub static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Bind a local port, safe from the spawn race above.
pub fn bind_local(port: u16) -> std::io::Result<std::net::TcpListener> {
    let _g = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::net::TcpListener::bind(("127.0.0.1", port))
}

/// Whether a local port is taken.
pub fn port_in_use(port: u16) -> bool {
    bind_local(port).is_err()
}

pub fn load_specs(path: &Path) -> Result<Vec<TunnelSpec>> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(Vec::new()),
        Ok(s) => {
            let perr = |e: serde_json::Error| ops_core::Error::Parse(format!("tunnels.json: {e}"));
            let mut v: serde_json::Value = serde_json::from_str(&s).map_err(perr)?;
            migrate_legacy(&mut v);
            serde_json::from_value(v).map_err(perr)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(ops_core::Error::Io(e)),
    }
}

/// The first version stored flat fields (context/namespace/kind/resource); move them into `target: {Kube: ...}`.
fn migrate_legacy(v: &mut serde_json::Value) {
    let Some(items) = v.as_array_mut() else { return };
    for item in items {
        let Some(o) = item.as_object_mut() else { continue };
        if o.contains_key("target") || !o.contains_key("namespace") {
            continue;
        }
        let mut kube = serde_json::Map::new();
        for k in ["context", "namespace", "kind", "resource"] {
            if let Some(val) = o.remove(k) {
                kube.insert(k.into(), val);
            }
        }
        o.insert("target".into(), serde_json::json!({ "Kube": kube }));
    }
}

pub fn save_specs(path: &Path, specs: &[TunnelSpec]) -> Result<()> {
    let json = serde_json::to_string_pretty(specs).map_err(|e| ops_core::Error::Parse(e.to_string()))?;
    atomic_write(path, &json)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A free port that is never handed out twice within one test process (tests run in parallel).
    /// Counts up from a pid-based start and probes only the candidate, so issued ports are never touched.
    pub fn unique_port() -> u16 {
        use std::sync::atomic::{AtomicU16, Ordering};
        static NEXT: AtomicU16 = AtomicU16::new(0);
        loop {
            let n = NEXT.fetch_add(1, Ordering::SeqCst);
            let port = 20000 + ((std::process::id() % 200) as u16) * 100 + (n % 100);
            if !port_in_use(port) {
                return port;
            }
        }
    }

    pub fn spec(id: &str, name: &str, local: u16) -> TunnelSpec {
        TunnelSpec {
            id: id.into(),
            name: name.into(),
            target: Target::Kube { context: None, namespace: "app".into(), kind: Kind::Svc, resource: "postgres".into() },
            local_port: local,
            remote_port: 5432,
        }
    }

    pub fn ssm(id: &str, name: &str, local: u16) -> TunnelSpec {
        TunnelSpec {
            id: id.into(),
            name: name.into(),
            target: Target::Ssm {
                profile: "stock-dev-oauth".into(),
                region: "ap-northeast-1".into(),
                instance_id: "i-0abc123".into(),
                instance_name: "bastion".into(),
                host: "pic-dev.x.ap-northeast-1.rds.amazonaws.com".into(),
            },
            local_port: local,
            remote_port: 5432,
        }
    }

    fn with_kube(mut s: TunnelSpec, f: impl FnOnce(&mut Option<String>, &mut String, &mut Kind, &mut String)) -> TunnelSpec {
        if let Target::Kube { context, namespace, kind, resource } = &mut s.target {
            f(context, namespace, kind, resource);
        }
        s
    }

    #[test]
    fn parse_port_rules() {
        assert_eq!(parse_port(" 5432 ", "Cổng").unwrap(), 5432);
        for bad in ["", "0", "65536", "-1", "abc", "80.5"] {
            assert!(parse_port(bad, "Local port").unwrap_err().starts_with("Local port"), "{bad}");
        }
    }

    #[test]
    fn kube_command_with_and_without_context() {
        let s = spec("1", "db", 15432);
        assert_eq!(
            build_command(&s),
            (Program::Kubectl, ["port-forward", "--address", "127.0.0.1", "-n", "app", "svc/postgres", "15432:5432"].map(String::from).to_vec())
        );
        let s = with_kube(s, |c, _, k, r| {
            *c = Some("arn:aws:eks:r:1:cluster/x".into());
            *k = Kind::Pod;
            *r = "api-0".into();
        });
        assert_eq!(
            build_command(&s).1,
            ["port-forward", "--address", "127.0.0.1", "--context", "arn:aws:eks:r:1:cluster/x", "-n", "app", "pod/api-0", "15432:5432"]
        );
    }

    #[test]
    fn ssm_command_matches_the_users_script() {
        let (prog, args) = build_command(&ssm("1", "rds", 15432));
        assert_eq!(prog, Program::Aws);
        assert_eq!(
            args,
            [
                "ssm", "start-session", "--profile", "stock-dev-oauth", "--region", "ap-northeast-1", "--target", "i-0abc123",
                "--document-name", "AWS-StartPortForwardingSessionToRemoteHost", "--parameters",
                "host=pic-dev.x.ap-northeast-1.rds.amazonaws.com,portNumber=5432,localPortNumber=15432"
            ]
        );
    }

    #[test]
    fn validate_kube_rejects_bad_input_and_flag_injection() {
        let ok = spec("1", "db", 15432);
        assert!(validate(&ok, &[]).is_ok());
        let mut b = ok.clone();
        b.name = "  ".into();
        assert!(validate(&b, &[]).is_err());
        for bad in ["--all", "-n", "", "a b", "x;y", ".hidden"] {
            assert!(validate(&with_kube(ok.clone(), |_, _, _, r| *r = bad.into()), &[]).is_err(), "resource {bad}");
            assert!(validate(&with_kube(ok.clone(), |_, n, _, _| *n = bad.into()), &[]).is_err(), "namespace {bad}");
        }
        assert!(validate(&with_kube(ok.clone(), |c, _, _, _| *c = Some("--kubeconfig=/x".into())), &[]).is_err());
        let mut b = ok.clone();
        b.local_port = 80;
        assert!(validate(&b, &[]).unwrap_err().contains("1024"));
        let mut b = ok.clone();
        b.remote_port = 0;
        assert!(validate(&b, &[]).is_err());
    }

    #[test]
    fn validate_ssm_fields_and_parameter_injection() {
        assert!(validate(&ssm("1", "rds", 15432), &[]).is_ok());
        let edit = |f: &dyn Fn(&mut String, &mut String, &mut String, &mut String)| {
            let mut s = ssm("1", "rds", 15432);
            if let Target::Ssm { profile, region, instance_id, host, .. } = &mut s.target {
                f(profile, region, instance_id, host);
            }
            validate(&s, &[])
        };
        assert!(edit(&|p, _, _, _| *p = "".into()).is_err());
        assert!(edit(&|p, _, _, _| *p = "--profile".into()).is_err());
        assert!(edit(&|_, r, _, _| *r = "ap northeast".into()).is_err());
        assert!(edit(&|_, _, i, _| *i = "bastion".into()).is_err());
        assert!(edit(&|_, _, i, _| *i = "i-xyz".into()).is_err());
        assert!(edit(&|_, _, _, h| *h = "db.example.com,portNumber=22".into()).is_err());
        assert!(edit(&|_, _, _, h| *h = "".into()).is_err());
        assert!(edit(&|_, _, i, _| *i = "mi-0abc".into()).is_ok());
    }

    #[test]
    fn validate_detects_duplicate_name_and_port_across_kinds() {
        let other = spec("2", "DB", 15432);
        assert!(validate(&ssm("1", "db", 16000), &[other.clone()]).unwrap_err().contains("named"));
        assert!(validate(&ssm("1", "cache", 15432), &[other]).unwrap_err().contains("15432"));
    }

    #[test]
    fn save_load_roundtrip_and_missing_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x/tunnels.json");
        assert!(load_specs(&p).unwrap().is_empty());
        let v = vec![spec("1", "db", 15432), ssm("2", "rds", 16379)];
        save_specs(&p, &v).unwrap();
        assert_eq!(load_specs(&p).unwrap(), v);
        std::fs::write(&p, "{not json").unwrap();
        assert!(load_specs(&p).is_err());
    }

    #[test]
    fn loads_the_flat_format_written_by_the_first_version() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("tunnels.json");
        std::fs::write(
            &p,
            r#"[{"id":"a","name":"db","context":null,"namespace":"app","kind":"Svc","resource":"postgres","local_port":15432,"remote_port":5432}]"#,
        )
        .unwrap();
        let v = load_specs(&p).unwrap();
        assert_eq!(v, vec![spec("a", "db", 15432)]);
    }

    #[test]
    fn port_in_use_detects_listener_and_ids_are_unique() {
        let port = unique_port();
        let l = bind_local(port).unwrap();
        assert!(port_in_use(port));
        drop(l);
        // Parallel tests may probe this port for an instant; retry a few times.
        let freed = (0..50).any(|_| {
            let free = !port_in_use(port);
            if !free {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            free
        });
        assert!(freed);
        assert_ne!(new_id(), new_id());
    }
}

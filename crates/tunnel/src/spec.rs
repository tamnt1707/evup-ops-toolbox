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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelSpec {
    pub id: String,
    pub name: String,
    /// None = context mặc định hiện tại của kubectl.
    pub context: Option<String>,
    pub namespace: String,
    pub kind: Kind,
    pub resource: String,
    pub local_port: u16,
    pub remote_port: u16,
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

/// Đọc cổng người dùng gõ vào; báo lỗi dễ hiểu.
pub fn parse_port(s: &str, field: &str) -> std::result::Result<u16, String> {
    let t = s.trim();
    match t.parse::<u32>() {
        Ok(p) if (1..=65535).contains(&p) => Ok(p as u16),
        _ => Err(format!("{field} phải là số từ 1 đến 65535")),
    }
}

fn kube_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && !s.starts_with(['-', '.'])
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

/// Kiểm tra một tunnel so với các tunnel khác (đã loại chính nó).
pub fn validate(spec: &TunnelSpec, others: &[TunnelSpec]) -> std::result::Result<(), String> {
    if spec.name.trim().is_empty() {
        return Err("Tên không được để trống".into());
    }
    if let Some(c) = &spec.context {
        if c.is_empty() || c.starts_with('-') {
            return Err("Context không hợp lệ".into());
        }
    }
    if !kube_name_ok(&spec.namespace) {
        return Err("Namespace không hợp lệ (chỉ chữ, số, '-' và '.')".into());
    }
    if !kube_name_ok(&spec.resource) {
        return Err("Tên tài nguyên không hợp lệ (chỉ chữ, số, '-' và '.')".into());
    }
    if spec.local_port < 1024 {
        return Err("Cổng local phải từ 1024 trở lên (cổng nhỏ hơn cần quyền root)".into());
    }
    if spec.remote_port == 0 {
        return Err("Cổng đích phải từ 1 đến 65535".into());
    }
    for o in others {
        if o.name.trim().eq_ignore_ascii_case(spec.name.trim()) {
            return Err(format!("Đã có tunnel tên \"{}\"", o.name));
        }
        if o.local_port == spec.local_port {
            return Err(format!("Cổng local {} đã dùng bởi tunnel \"{}\"", spec.local_port, o.name));
        }
    }
    Ok(())
}

/// Tham số cho kubectl; chỉ nghe trên 127.0.0.1.
pub fn build_args(spec: &TunnelSpec) -> Vec<String> {
    let mut a = vec!["port-forward".to_string(), "--address".into(), "127.0.0.1".into()];
    if let Some(c) = &spec.context {
        a.push("--context".into());
        a.push(c.clone());
    }
    a.push("-n".into());
    a.push(spec.namespace.clone());
    a.push(format!("{}/{}", spec.kind.as_str(), spec.resource));
    a.push(format!("{}:{}", spec.local_port, spec.remote_port));
    a
}

/// Cổng local có đang bị chiếm không.
pub fn port_in_use(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

pub fn load_specs(path: &Path) -> Result<Vec<TunnelSpec>> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(Vec::new()),
        Ok(s) => serde_json::from_str(&s).map_err(|e| ops_core::Error::Parse(format!("tunnels.json: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(ops_core::Error::Io(e)),
    }
}

pub fn save_specs(path: &Path, specs: &[TunnelSpec]) -> Result<()> {
    let json = serde_json::to_string_pretty(specs).map_err(|e| ops_core::Error::Parse(e.to_string()))?;
    atomic_write(path, &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn spec(id: &str, name: &str, local: u16) -> TunnelSpec {
        TunnelSpec {
            id: id.into(),
            name: name.into(),
            context: None,
            namespace: "app".into(),
            kind: Kind::Svc,
            resource: "postgres".into(),
            local_port: local,
            remote_port: 5432,
        }
    }

    #[test]
    fn parse_port_rules() {
        assert_eq!(parse_port(" 5432 ", "Cổng").unwrap(), 5432);
        for bad in ["", "0", "65536", "-1", "abc", "80.5"] {
            assert!(parse_port(bad, "Cổng local").unwrap_err().starts_with("Cổng local"), "{bad}");
        }
    }

    #[test]
    fn args_for_svc_with_and_without_context() {
        let mut s = spec("1", "db", 15432);
        assert_eq!(
            build_args(&s),
            ["port-forward", "--address", "127.0.0.1", "-n", "app", "svc/postgres", "15432:5432"]
        );
        s.context = Some("arn:aws:eks:r:1:cluster/x".into());
        s.kind = Kind::Pod;
        s.resource = "api-0".into();
        assert_eq!(
            build_args(&s),
            ["port-forward", "--address", "127.0.0.1", "--context", "arn:aws:eks:r:1:cluster/x", "-n", "app", "pod/api-0", "15432:5432"]
        );
    }

    #[test]
    fn validate_rejects_bad_input_and_flag_injection() {
        let ok = spec("1", "db", 15432);
        assert!(validate(&ok, &[]).is_ok());
        let mut b = ok.clone();
        b.name = "  ".into();
        assert!(validate(&b, &[]).is_err());
        for bad in ["--all", "-n", "", "a b", "x;y", ".hidden"] {
            let mut b = ok.clone();
            b.resource = bad.into();
            assert!(validate(&b, &[]).is_err(), "resource {bad}");
            let mut b = ok.clone();
            b.namespace = bad.into();
            assert!(validate(&b, &[]).is_err(), "namespace {bad}");
        }
        let mut b = ok.clone();
        b.context = Some("--kubeconfig=/x".into());
        assert!(validate(&b, &[]).is_err());
        let mut b = ok.clone();
        b.local_port = 80;
        assert!(validate(&b, &[]).unwrap_err().contains("1024"));
        let mut b = ok.clone();
        b.remote_port = 0;
        assert!(validate(&b, &[]).is_err());
    }

    #[test]
    fn validate_detects_duplicate_name_and_port() {
        let other = spec("2", "DB", 15432);
        assert!(validate(&spec("1", "db", 16000), &[other.clone()]).unwrap_err().contains("tên"));
        assert!(validate(&spec("1", "cache", 15432), &[other]).unwrap_err().contains("15432"));
    }

    #[test]
    fn save_load_roundtrip_and_missing_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x/tunnels.json");
        assert!(load_specs(&p).unwrap().is_empty());
        let v = vec![spec("1", "db", 15432), spec("2", "cache", 16379)];
        save_specs(&p, &v).unwrap();
        assert_eq!(load_specs(&p).unwrap(), v);
        std::fs::write(&p, "{not json").unwrap();
        assert!(load_specs(&p).is_err());
    }

    #[test]
    fn port_in_use_detects_listener_and_ids_are_unique() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(port_in_use(port));
        drop(l);
        assert!(!port_in_use(port));
        assert_ne!(new_id(), new_id());
    }
}

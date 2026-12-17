//! Quét namespace / service / pod (chỉ đọc) để chọn đích cho tunnel.
use ops_core::{run_cmd, Error, Result};
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub name: String,
    pub ports: Vec<u16>,
}

pub fn resolve_kubectl() -> String {
    ops_core::resolve_bin_in(
        "kubectl",
        &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"],
        std::env::var("PATH").ok().as_deref(),
    )
}

#[derive(Deserialize)]
struct List {
    #[serde(default)]
    items: Vec<Item>,
}
#[derive(Deserialize)]
struct Item {
    metadata: Meta,
    #[serde(default)]
    spec: Option<Spec>,
    #[serde(default)]
    status: Option<Status>,
}
#[derive(Deserialize)]
struct Meta {
    name: String,
}
#[derive(Deserialize, Default)]
struct Spec {
    #[serde(default)]
    ports: Option<Vec<SvcPort>>,
    #[serde(default)]
    containers: Option<Vec<Container>>,
}
#[derive(Deserialize)]
struct SvcPort {
    port: u16,
}
#[derive(Deserialize)]
struct Container {
    #[serde(default)]
    ports: Option<Vec<ContainerPort>>,
}
#[derive(Deserialize)]
struct ContainerPort {
    #[serde(rename = "containerPort")]
    container_port: u16,
}
#[derive(Deserialize)]
struct Status {
    phase: Option<String>,
}

fn name_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with(['-', '.']) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

fn run(bin: &str, context: Option<&str>, args: &[&str]) -> Result<String> {
    if let Some(c) = context {
        if c.is_empty() || c.starts_with('-') {
            return Err(Error::Command("context không hợp lệ".into()));
        }
    }
    let mut full: Vec<&str> = vec!["--request-timeout=15s"];
    if let Some(c) = context {
        full.push("--context");
        full.push(c);
    }
    full.extend_from_slice(args);
    let o = run_cmd(bin, &full, Duration::from_secs(25))?;
    if o.status_ok {
        Ok(o.stdout)
    } else {
        Err(Error::Command(o.stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("kubectl lỗi").trim().to_string()))
    }
}

fn parse_list(json: &str) -> Result<List> {
    serde_json::from_str(json).map_err(|e| Error::Parse(format!("kubectl: {e}")))
}

pub fn list_namespaces_with(bin: &str, context: Option<&str>) -> Result<Vec<String>> {
    let l = parse_list(&run(bin, context, &["get", "namespaces", "-o", "json"])?)?;
    let mut v: Vec<String> = l.items.into_iter().map(|i| i.metadata.name).collect();
    v.sort();
    Ok(v)
}

pub fn list_services_with(bin: &str, context: Option<&str>, ns: &str) -> Result<Vec<Resource>> {
    if !name_ok(ns) {
        return Err(Error::Command("namespace không hợp lệ".into()));
    }
    let l = parse_list(&run(bin, context, &["-n", ns, "get", "services", "-o", "json"])?)?;
    let mut v: Vec<Resource> = l
        .items
        .into_iter()
        .map(|i| Resource {
            name: i.metadata.name,
            ports: i.spec.and_then(|s| s.ports).unwrap_or_default().into_iter().map(|p| p.port).collect(),
        })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}

/// Chỉ pod đang Running.
pub fn list_pods_with(bin: &str, context: Option<&str>, ns: &str) -> Result<Vec<Resource>> {
    if !name_ok(ns) {
        return Err(Error::Command("namespace không hợp lệ".into()));
    }
    let l = parse_list(&run(bin, context, &["-n", ns, "get", "pods", "-o", "json"])?)?;
    let mut v: Vec<Resource> = l
        .items
        .into_iter()
        .filter(|i| i.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Running"))
        .map(|i| Resource {
            name: i.metadata.name,
            ports: i
                .spec
                .and_then(|s| s.containers)
                .unwrap_or_default()
                .into_iter()
                .flat_map(|c| c.ports.unwrap_or_default())
                .map(|p| p.container_port)
                .collect(),
        })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_kubectl(d: &std::path::Path, body: &str) -> String {
        let p = d.join("kubectl");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn namespaces_sorted_and_context_passed() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("args");
        let bin = fake_kubectl(
            d.path(),
            &format!("echo \"$@\" > {}\necho '{{\"items\":[{{\"metadata\":{{\"name\":\"kube-system\"}}}},{{\"metadata\":{{\"name\":\"app\"}}}}]}}'", out.display()),
        );
        assert_eq!(list_namespaces_with(&bin, Some("ctx-a")).unwrap(), ["app", "kube-system"]);
        assert_eq!(
            std::fs::read_to_string(&out).unwrap().trim(),
            "--request-timeout=15s --context ctx-a get namespaces -o json"
        );
    }

    #[test]
    fn services_and_running_pods_with_ports() {
        let d = tempfile::tempdir().unwrap();
        let bin = fake_kubectl(
            d.path(),
            r#"case "$*" in
*services*) echo '{"items":[{"metadata":{"name":"postgres"},"spec":{"ports":[{"port":5432}]}},{"metadata":{"name":"headless"},"spec":{"ports":null}}]}';;
*pods*) echo '{"items":[{"metadata":{"name":"api-1"},"status":{"phase":"Running"},"spec":{"containers":[{"ports":[{"containerPort":8080}]},{}]}},{"metadata":{"name":"job-1"},"status":{"phase":"Succeeded"},"spec":{"containers":[]}}]}';;
esac"#,
        );
        let s = list_services_with(&bin, None, "app").unwrap();
        assert_eq!(s, vec![Resource { name: "headless".into(), ports: vec![] }, Resource { name: "postgres".into(), ports: vec![5432] }]);
        let p = list_pods_with(&bin, None, "app").unwrap();
        assert_eq!(p, vec![Resource { name: "api-1".into(), ports: vec![8080] }]);
    }

    #[test]
    fn bad_input_never_reaches_kubectl_and_errors_are_readable() {
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("ran");
        let bin = fake_kubectl(d.path(), &format!("touch {}", marker.display()));
        assert!(list_services_with(&bin, None, "--all-namespaces").is_err());
        assert!(list_pods_with(&bin, None, "a b").is_err());
        assert!(list_namespaces_with(&bin, Some("--kubeconfig=/x")).is_err());
        assert!(!marker.exists());
        let bin2 = fake_kubectl(d.path(), "echo 'Unable to connect to the server' >&2\nexit 1");
        assert!(list_namespaces_with(&bin2, None).unwrap_err().to_string().contains("Unable to connect"));
    }
}

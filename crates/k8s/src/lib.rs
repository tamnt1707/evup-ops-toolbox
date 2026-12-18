//! Kubernetes: read kubeconfig and set current-context without touching the rest of the file.
mod discover;
use ops_core::tr;
pub use discover::*;

use ops_core::{atomic_write, Error, Result};
use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub name: String,
    pub cluster: String,
    pub is_eks: bool,
    pub is_prod: bool,
    pub aws_profile: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct KubeConfig {
    pub contexts: Vec<Context>,
    pub current: Option<String>,
}

/// Errs on the safe side: "prod" anywhere counts as PROD (even "product-dev").
pub fn is_prod_name(name: &str) -> bool {
    name.to_lowercase().contains("prod")
}

/// kubectl writes `contexts: null` when empty; `#[serde(default)]` does not catch an explicit null.
fn null_vec<'de, D, T>(d: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize, Default)]
struct Raw {
    #[serde(default, deserialize_with = "null_vec")]
    contexts: Vec<RawNamedCtx>,
    #[serde(default, deserialize_with = "null_vec")]
    clusters: Vec<RawNamedCluster>,
    #[serde(default, deserialize_with = "null_vec")]
    users: Vec<RawNamedUser>,
    #[serde(rename = "current-context")]
    current_context: Option<String>,
}
#[derive(Deserialize)]
struct RawNamedCtx {
    name: String,
    #[serde(default)]
    context: Option<RawCtx>,
}
#[derive(Deserialize)]
struct RawCtx {
    cluster: Option<String>,
    user: Option<String>,
}
#[derive(Deserialize)]
struct RawNamedCluster {
    name: String,
    #[serde(default)]
    cluster: Option<RawCluster>,
}
#[derive(Deserialize, Default)]
struct RawCluster {
    server: Option<String>,
}
#[derive(Deserialize)]
struct RawNamedUser {
    name: String,
    #[serde(default)]
    user: Option<RawUser>,
}
#[derive(Deserialize, Default)]
struct RawUser {
    exec: Option<RawExec>,
}
#[derive(Deserialize, Default)]
struct RawExec {
    #[serde(default, deserialize_with = "null_vec")]
    args: Vec<String>,
    #[serde(default)]
    env: Option<Vec<RawEnv>>,
}
#[derive(Deserialize)]
struct RawEnv {
    name: String,
    value: Option<String>,
}

pub fn parse_kubeconfig(yaml: &str) -> Result<KubeConfig> {
    if yaml.trim().is_empty() {
        return Ok(KubeConfig::default());
    }
    let raw: Raw = serde_yaml_ng::from_str(yaml).map_err(|e| Error::Parse(e.to_string()))?;
    let contexts = raw
        .contexts
        .iter()
        .map(|c| {
            let cluster = c.context.as_ref().and_then(|x| x.cluster.clone()).unwrap_or_default();
            let user = c.context.as_ref().and_then(|x| x.user.as_deref()).and_then(|u| raw.users.iter().find(|x| x.name == u));
            let exec = user.and_then(|u| u.user.as_ref()).and_then(|u| u.exec.as_ref());
            let aws_profile = exec.and_then(|e| {
                e.env.as_ref()?.iter().find(|v| v.name == "AWS_PROFILE").and_then(|v| v.value.clone())
            });
            let server = raw
                .clusters
                .iter()
                .find(|x| x.name == cluster)
                .and_then(|x| x.cluster.as_ref())
                .and_then(|x| x.server.clone())
                .unwrap_or_default();
            let is_eks = c.name.contains("arn:aws:eks:")
                || cluster.contains("arn:aws:eks:")
                || server.contains(".eks.amazonaws.com")
                || exec.is_some_and(|e| e.args.iter().any(|a| a == "eks"));
            Context {
                is_prod: is_prod_name(&c.name)
                    || is_prod_name(&cluster)
                    || aws_profile.as_deref().is_some_and(is_prod_name),
                name: c.name.clone(),
                cluster,
                is_eks,
                aws_profile,
            }
        })
        .collect();
    Ok(KubeConfig { contexts, current: raw.current_context.filter(|s| !s.is_empty()) })
}

pub fn load_kubeconfig(path: &Path) -> Result<KubeConfig> {
    match std::fs::read_to_string(path) {
        Ok(s) => parse_kubeconfig(&s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(KubeConfig::default()),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Only replace/insert the top-level `current-context:` line; every other byte is kept.
pub fn set_current_context(path: &Path, name: &str) -> Result<()> {
    let text = std::fs::read_to_string(path)?;
    let cfg = parse_kubeconfig(&text)?;
    if !cfg.contexts.iter().any(|c| c.name == name) {
        return Err(Error::Command(tr!("no such context: {name}", "context không tồn tại: {name}")));
    }
    let new_line = format!("current-context: {}", yaml_scalar(name));
    let mut out = String::with_capacity(text.len() + new_line.len() + 1);
    let mut replaced = false;
    for seg in text.split_inclusive('\n') {
        if !replaced && seg.starts_with("current-context:") {
            let eol = &seg[seg.trim_end_matches(['\n', '\r']).len()..];
            out.push_str(&new_line);
            out.push_str(eol);
            replaced = true;
        } else {
            out.push_str(seg);
        }
    }
    if !replaced {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&new_line);
        out.push('\n');
    }
    // Safety net: the result must parse, have the right context and keep the context list intact.
    let after = parse_kubeconfig(&out)
        .map_err(|e| Error::Parse(tr!("cannot edit this kubeconfig safely (file left unchanged): {e}", "không sửa an toàn được kubeconfig này (giữ nguyên file): {e}")))?;
    let names = |k: &KubeConfig| k.contexts.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    if after.current.as_deref() != Some(name) || names(&after) != names(&cfg) {
        return Err(Error::Parse(tr!("cannot edit this kubeconfig safely (file left unchanged)", "không sửa an toàn được kubeconfig này (giữ nguyên file)")));
    }
    atomic_write(path, &out)
}

/// Leave unquoted only when certainly a plain YAML string; otherwise always single-quote.
fn yaml_scalar(s: &str) -> String {
    let body_ok = |c: char| c.is_ascii_alphanumeric() || "._/-".contains(c);
    let mut parts = s.split(':');
    let head_ok = parts
        .next()
        .is_some_and(|h| h.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) && h.chars().all(body_ok));
    let rest_ok = parts.all(|p| !p.is_empty() && p.chars().all(body_ok));
    let lower = s.to_ascii_lowercase();
    let keyword = ["null", "true", "false", "yes", "no", "on", "off", "y", "n", "~"].contains(&lower.as_str());
    let numeric = s.parse::<f64>().is_ok() || s.chars().all(|c| c.is_ascii_digit() || c == '_');
    if head_ok && rest_ok && !keyword && !numeric {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "arn:aws:eks:ap-northeast-1:539516441248:cluster/pic-kabu-dev-eks";
    const PROD: &str = "arn:aws:eks:ap-northeast-1:539516441248:cluster/pic-kabu-prod-eks";

    fn sample() -> String {
        format!(
            "apiVersion: v1
kind: Config
clusters:
- name: {DEV}
  cluster:
    server: https://ABC.gr7.ap-northeast-1.eks.amazonaws.com
- name: {PROD}
  cluster:
    server: https://DEF.gr7.ap-northeast-1.eks.amazonaws.com
- name: orbstack
  cluster:
    server: https://127.0.0.1:26443
contexts:
- name: {DEV}
  context:
    cluster: {DEV}
    user: {DEV}
- name: {PROD}
  context:
    cluster: {PROD}
    user: {PROD}
- name: orbstack
  context:
    cluster: orbstack
    user: orbstack
current-context: orbstack
users:
- name: {DEV}
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: aws
      args: [eks, get-token, --cluster-name, pic-kabu-dev-eks]
      env:
      - name: AWS_PROFILE
        value: stock-dev
- name: {PROD}
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: aws
      args: [eks, get-token, --cluster-name, pic-kabu-prod-eks]
      env:
      - name: AWS_PROFILE
        value: stock-prod
- name: orbstack
  user:
    client-certificate-data: AAAA
"
        )
    }

    #[test]
    fn parses_contexts_flags_and_profile() {
        let k = parse_kubeconfig(&sample()).unwrap();
        assert_eq!(k.current.as_deref(), Some("orbstack"));
        assert_eq!(k.contexts.len(), 3);
        let by = |n: &str| k.contexts.iter().find(|c| c.name == n).unwrap().clone();
        assert!(by(DEV).is_eks && !by(DEV).is_prod);
        assert_eq!(by(DEV).aws_profile.as_deref(), Some("stock-dev"));
        assert!(by(PROD).is_eks && by(PROD).is_prod);
        assert!(!by("orbstack").is_eks && by("orbstack").aws_profile.is_none());
    }

    #[test]
    fn prod_name_heuristic() {
        assert!(is_prod_name("product-dev")); // errs on the safe side
        assert!(is_prod_name("PROD"));
        assert!(!is_prod_name("orbstack"));
    }

    #[test]
    fn empty_and_missing_are_ok() {
        assert!(parse_kubeconfig("").unwrap().contexts.is_empty());
        let d = tempfile::tempdir().unwrap();
        assert!(load_kubeconfig(&d.path().join("nope")).unwrap().contexts.is_empty());
    }

    #[test]
    fn set_current_context_changes_only_that_line() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config");
        let orig = sample();
        std::fs::write(&p, &orig).unwrap();
        set_current_context(&p, DEV).unwrap();
        let now = std::fs::read_to_string(&p).unwrap();
        assert_eq!(load_kubeconfig(&p).unwrap().current.as_deref(), Some(DEV));
        assert_eq!(now.replace(&format!("current-context: {DEV}"), "current-context: orbstack"), orig);
        set_current_context(&p, "orbstack").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), orig);
    }

    #[test]
    fn inserts_when_missing_and_rejects_unknown() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config");
        let orig = sample().replace("current-context: orbstack\n", "");
        std::fs::write(&p, &orig).unwrap();
        set_current_context(&p, "orbstack").unwrap();
        assert_eq!(load_kubeconfig(&p).unwrap().current.as_deref(), Some("orbstack"));
        let before = std::fs::read_to_string(&p).unwrap();
        assert!(set_current_context(&p, "nope").is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), before);
    }

    fn two_ctx(extra_key_line: &str) -> String {
        format!("apiVersion: v1\nclusters: []\ncontexts:\n- name: a\n  context: {{cluster: a, user: u}}\n- name: x\n  context: {{cluster: a, user: u}}\n{extra_key_line}users: []\n")
    }

    #[test]
    fn null_collections_parse() {
        let k = parse_kubeconfig("apiVersion: v1\nclusters: null\ncontexts: null\nusers: null\ncurrent-context: \"\"\n").unwrap();
        assert!(k.contexts.is_empty() && k.current.is_none());
        let y = "contexts:\n- name: a\n  context: {cluster: c, user: u}\nusers:\n- name: u\n  user:\n    exec: {command: aws, args: null}\n";
        assert_eq!(parse_kubeconfig(y).unwrap().contexts.len(), 1);
    }

    #[test]
    fn prod_detected_via_cluster_or_profile_not_only_name() {
        let y = "clusters:\n- name: arn:aws:eks:r:1:cluster/kabu-prod-eks\n  cluster: {}\ncontexts:\n- name: kabu\n  context: {cluster: 'arn:aws:eks:r:1:cluster/kabu-prod-eks', user: u}\n- name: other\n  context: {cluster: z, user: v}\nusers:\n- name: v\n  user:\n    exec:\n      command: aws\n      env: [{name: AWS_PROFILE, value: stock-prod}]\n";
        let k = parse_kubeconfig(y).unwrap();
        assert!(k.contexts.iter().all(|c| c.is_prod));
    }

    #[test]
    fn awkward_names_roundtrip() {
        for n in ["null", "true", "123", "@x", "a:", "with space", "it's", "a: b", "plain-name_1.x/y", "arn:aws:eks:r:1:cluster/x"] {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("c");
            let y = format!("contexts:\n- name: '{}'\n  context: {{cluster: a, user: u}}\n- name: other\n  context: {{cluster: a, user: u}}\ncurrent-context: other\n", n.replace('\'', "''"));
            std::fs::write(&p, y).unwrap();
            set_current_context(&p, n).unwrap();
            assert_eq!(load_kubeconfig(&p).unwrap().current.as_deref(), Some(n), "{n}");
        }
    }

    #[test]
    fn refuses_json_style_and_quoted_key_without_touching_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c");
        let json = r#"{"contexts":[{"name":"a","context":{"cluster":"a","user":"u"}},{"name":"x","context":{"cluster":"a","user":"u"}}],"current-context":"a"}"#;
        for body in [json.to_string(), two_ctx("\"current-context\": a\n")] {
            std::fs::write(&p, &body).unwrap();
            let r = set_current_context(&p, "x");
            // either write correctly (reads back current = x) or refuse and leave the file untouched
            match r {
                Ok(()) => assert_eq!(load_kubeconfig(&p).unwrap().current.as_deref(), Some("x")),
                Err(_) => assert_eq!(std::fs::read_to_string(&p).unwrap(), body),
            }
        }
        std::fs::write(&p, json).unwrap();
        assert!(set_current_context(&p, "x").is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), json);
    }
}

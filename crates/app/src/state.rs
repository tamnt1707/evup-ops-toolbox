use ops_aws::{LoginStatus, Profile};
use ops_k8s::Context;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Paths {
    pub aws_config: PathBuf,
    pub aws_credentials: PathBuf,
    pub kubeconfig: PathBuf,
    pub env_file: PathBuf,
    pub tunnels_file: PathBuf,
}

impl Paths {
    pub fn default_home() -> Paths {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        Paths {
            aws_config: home.join(".aws/config"),
            aws_credentials: home.join(".aws/credentials"),
            kubeconfig: pick_kubeconfig(kubeconfig_env().as_deref(), &home),
            env_file: home.join(".config/ops-toolbox/env"),
            tunnels_file: home.join(".config/ops-toolbox/tunnels.json"),
        }
    }
}

/// The process KUBECONFIG; if absent (launched from Finder), ask the user's login shell.
fn kubeconfig_env() -> Option<String> {
    if let Some(v) = std::env::var("KUBECONFIG").ok().filter(|v| !v.is_empty()) {
        return Some(v);
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/bash" }.into());
    let out = ops_core::run_cmd(
        &shell,
        &["-ilc", "printf '__OPS_KC__%s__OPS_END__' \"$KUBECONFIG\""],
        std::time::Duration::from_secs(3),
    )
    .ok()?;
    parse_marked(&out.stdout)
}

/// Take the value between the two markers, ignoring anything the shell rc files print.
pub fn parse_marked(out: &str) -> Option<String> {
    let start = out.find("__OPS_KC__")? + "__OPS_KC__".len();
    let end = out[start..].find("__OPS_END__")? + start;
    let v = out[start..end].trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// Mirrors how kubectl writes: with several files in KUBECONFIG, use the one that already has `current-context`,
/// otherwise the first; empty or unset means `~/.kube/config`.
pub fn pick_kubeconfig(env: Option<&str>, home: &std::path::Path) -> PathBuf {
    let paths: Vec<PathBuf> = env
        .unwrap_or("")
        .split(':')
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect();
    let has_current = |p: &PathBuf| std::fs::read_to_string(p).is_ok_and(|t| t.lines().any(|l| l.starts_with("current-context:")));
    paths
        .iter()
        .find(|p| has_current(p))
        .or(paths.first())
        .cloned()
        .unwrap_or_else(|| home.join(".kube/config"))
}

#[derive(Debug, Clone, Default)]
pub struct AppState {
    /// Incremented on every state change so the UI can drop late, stale snapshots.
    pub version: u64,
    pub profiles: Vec<(Profile, LoginStatus)>,
    pub selected: Option<String>,
    pub contexts: Vec<Context>,
    pub tunnels: Vec<(ops_tunnel::TunnelSpec, ops_tunnel::TunnelStatus)>,
    pub current_context: Option<String>,
    pub error: Option<String>,
}

impl AppState {
    pub fn status_of(&self, profile: &str) -> Option<&LoginStatus> {
        self.profiles.iter().find(|(p, _)| p.name == profile).map(|(_, s)| s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_marked_ignores_shell_noise() {
        assert_eq!(parse_marked("welcome!\n__OPS_KC__/a:/b__OPS_END__\nbye"), Some("/a:/b".into()));
        assert_eq!(parse_marked("noise __OPS_KC____OPS_END__"), None);
        assert_eq!(parse_marked("no markers"), None);
    }

    #[test]
    fn pick_kubeconfig_rules() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, "contexts: []\n").unwrap();
        std::fs::write(&b, "current-context: x\n").unwrap();
        let home = std::path::Path::new("/home/u");
        let both = format!("{}:{}", a.display(), b.display());
        assert_eq!(pick_kubeconfig(Some(&both), home), b);
        assert_eq!(pick_kubeconfig(Some(&format!("{}:{}", a.display(), d.path().join("zz").display())), home), a);
        assert_eq!(pick_kubeconfig(Some(""), home), home.join(".kube/config"));
        assert_eq!(pick_kubeconfig(None, home), home.join(".kube/config"));
    }
}

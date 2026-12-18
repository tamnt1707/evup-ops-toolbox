use ops_core::tr;
use crate::{envfile, AppState, Paths};
use ops_aws::{LoginStatus, Profile};
use ops_tunnel::{Bins, Target, TunnelManager, TunnelSpec, TunnelStatus};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub type Checker = Arc<dyn Fn(&Profile) -> LoginStatus + Send + Sync>;
pub type Spawner = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;
pub type OnChange = Arc<dyn Fn(AppState) + Send + Sync>;
pub type Login = Arc<dyn Fn(&Profile) -> ops_core::Result<()> + Send + Sync>;

#[derive(Clone)]
pub struct Controller {
    paths: Paths,
    state: Arc<Mutex<AppState>>,
    checker: Checker,
    spawner: Spawner,
    on_change: OnChange,
    /// Per profile: (latest check generation, number of checks running).
    checks: Arc<Mutex<HashMap<String, (u64, usize)>>>,
    login: Login,
    tunnels: Arc<TunnelManager>,
}

fn mutate_shared(state: &Arc<Mutex<AppState>>, on_change: &OnChange, f: impl FnOnce(&mut AppState)) {
    let snap = {
        let mut s = state.lock().unwrap();
        f(&mut s);
        s.version += 1;
        s.clone()
    };
    on_change(snap);
}

fn make_tunnels(bins: Bins, state: &Arc<Mutex<AppState>>, on_change: &OnChange) -> Arc<TunnelManager> {
    let (state, on_change) = (state.clone(), on_change.clone());
    Arc::new(TunnelManager::new(
        bins,
        Arc::new(move |id, st| {
            mutate_shared(&state, &on_change, |s| {
                if let Some(e) = s.tunnels.iter_mut().find(|(t, _)| t.id == id) {
                    e.1 = st.clone();
                }
            });
        }),
    ))
}

impl Controller {
    pub fn new(paths: Paths, on_change: impl Fn(AppState) + Send + Sync + 'static) -> Self {
        Self::with_parts(
            paths,
            Arc::new(ops_aws::check_login),
            Arc::new(|f| {
                std::thread::spawn(f);
            }),
            Arc::new(on_change),
        )
    }

    /// Allows injecting the checker/spawner (tests run synchronously and never call the real `aws`).
    pub fn with_parts(paths: Paths, checker: Checker, spawner: Spawner, on_change: OnChange) -> Self {
        let state = Arc::new(Mutex::new(AppState::default()));
        let tunnels = make_tunnels(Bins::detect(), &state, &on_change);
        Controller {
            paths,
            state,
            tunnels,
            checker,
            spawner,
            on_change,
            checks: Arc::new(Mutex::new(HashMap::new())),
            login: Arc::new(ops_aws::run_login),
        }
    }

    /// Replace how login works (tests never call the real `aws`).
    pub fn with_login(mut self, login: Login) -> Self {
        self.login = login;
        self
    }

    /// Replace the kubectl/aws/plugin paths (tests use fakes). Call before any tunnel is running.
    pub fn with_bins(mut self, bins: Bins) -> Self {
        self.tunnels = make_tunnels(bins, &self.state, &self.on_change);
        self
    }

    pub fn with_kubectl(self, bin: &str) -> Self {
        let b = Bins { kubectl: bin.to_string(), ..Bins::detect() };
        self.with_bins(b)
    }

    pub fn snapshot(&self) -> AppState {
        self.state.lock().unwrap().clone()
    }

    fn mutate(&self, f: impl FnOnce(&mut AppState)) {
        mutate_shared(&self.state, &self.on_change, f);
    }

    /// Reload profiles and contexts; check the login of auto-checkable profiles.
    pub fn refresh_all(&self) {
        let profiles = ops_aws::load_profiles(&self.paths.aws_config, &self.paths.aws_credentials);
        let kube = ops_k8s::load_kubeconfig(&self.paths.kubeconfig);
        let selected = envfile::read_env(&self.paths.env_file);
        let specs = ops_tunnel::load_specs(&self.paths.tunnels_file);
        if let Ok(list) = &specs {
            self.tunnels.adopt(list);
        }
        let mut errs = Vec::new();
        self.mutate(|s| {
            match profiles {
                Ok(list) => {
                    s.profiles = list
                        .into_iter()
                        .map(|p| {
                            let st = s
                                .status_of(&p.name)
                                .cloned()
                                .unwrap_or(LoginStatus::Unknown);
                            (p, st)
                        })
                        .collect()
                }
                Err(e) => errs.push(format!("aws: {e}")),
            }
            match kube {
                Ok(k) => {
                    s.contexts = k.contexts;
                    s.current_context = k.current;
                }
                Err(e) => errs.push(format!("kube: {e}")),
            }
            match specs {
                Ok(list) => s.tunnels = list.into_iter().map(|t| { let st = self.tunnels.status(&t.id); (t, st) }).collect(),
                Err(e) => errs.push(format!("tunnels: {e}")),
            }
            s.selected = selected;
            s.error = (!errs.is_empty()).then(|| errs.join("; "));
        });
        let to_check: Vec<String> = self
            .snapshot()
            .profiles
            .iter()
            .filter(|(p, _)| p.kind.auto_checkable())
            .map(|(p, _)| p.name.clone())
            .collect();
        for n in to_check {
            self.start_check(&n, false);
        }
    }

    /// Manually check one profile (any kind) in the background; always supersedes older results.
    pub fn check_profile(&self, name: &str) {
        self.start_check(name, true);
    }

    /// `force=false` (automatic): skip if a check is already running, to avoid piling up `aws` processes.
    fn start_check(&self, name: &str, force: bool) {
        let gen = {
            let mut m = self.checks.lock().unwrap();
            let e = m.entry(name.to_string()).or_insert((0, 0));
            if !force && e.1 > 0 {
                return;
            }
            e.0 += 1;
            e.1 += 1;
            e.0
        };
        let Some(profile) = self.snapshot().profiles.into_iter().map(|(p, _)| p).find(|p| p.name == name) else {
            if let Some(e) = self.checks.lock().unwrap().get_mut(name) {
                e.1 -= 1;
            }
            return;
        };
        let this = self.clone();
        (self.spawner)(Box::new(move || {
            let st = (this.checker)(&profile);
            let latest = {
                let mut m = this.checks.lock().unwrap();
                let e = m.get_mut(&profile.name).expect("check entry");
                e.1 -= 1;
                e.0 == gen
            };
            if latest {
                this.mutate(|s| {
                    if let Some(e) = s.profiles.iter_mut().find(|(p, _)| p.name == profile.name) {
                        e.1 = st;
                    }
                });
            }
        }));
    }

    pub fn select_profile(&self, name: &str) {
        match envfile::write_env(&self.paths.env_file, name) {
            Ok(()) => self.mutate(|s| s.selected = Some(name.to_string())),
            Err(e) => self.mutate(|s| s.error = Some(tr!("could not write the env file: {e}", "không ghi được file env: {e}"))),
        }
        self.check_profile(name);
    }

    /// Log in in the background; when done (even on failure) check the status again.
    pub fn login_profile(&self, name: &str) {
        let Some(p) = self.snapshot().profiles.into_iter().map(|(p, _)| p).find(|p| p.name == name) else {
            return;
        };
        let this = self.clone();
        (self.spawner)(Box::new(move || {
            if let Err(e) = (this.login)(&p) {
                this.mutate(|s| s.error = Some(tr!("login: {e}", "đăng nhập: {e}")));
            }
            this.check_profile(&p.name);
        }));
    }

    /// Reload local config files (no `aws` calls); notify the UI only when something changed.
    /// Picks up changes made by other tools (kubectx, aws configure...) without needing a focus event.
    pub fn reload_files(&self) {
        let profiles = ops_aws::load_profiles(&self.paths.aws_config, &self.paths.aws_credentials);
        let kube = ops_k8s::load_kubeconfig(&self.paths.kubeconfig);
        let selected = envfile::read_env(&self.paths.env_file);
        let cur = self.snapshot();
        let mut changed = cur.selected != selected;
        if let Ok(list) = &profiles {
            let old: Vec<_> = cur.profiles.iter().map(|(p, _)| p).collect();
            changed |= old.len() != list.len() || old.iter().zip(list).any(|(a, b)| *a != b);
        }
        if let Ok(k) = &kube {
            changed |= cur.current_context != k.current || cur.contexts != k.contexts;
        }
        if !changed {
            return;
        }
        // A real change: reload everything (keeps old login states; new profiles get checked).
        self.refresh_all();
    }

    /// Warning text for the delete-profile confirmation.
    pub fn delete_warning(&self, name: &str) -> String {
        let s = self.snapshot();
        let cfg = std::fs::read_to_string(&self.paths.aws_config).unwrap_or_default();
        let mut msg = tr!(
            "Delete profile \"{name}\" from {} and {}, including its access keys. Backups: *.ops-bak in the same folder.",
            "Xoá profile \"{name}\" khỏi {} và {}, kể cả access key. Bản sao lưu: *.ops-bak cùng thư mục.",
            self.paths.aws_config.display(),
            self.paths.aws_credentials.display()
        );
        let deps = ops_aws::dependents_in(&cfg, name);
        if !deps.is_empty() {
            msg.push_str(&tr!(" Profiles using it as source_profile (they will break): {}.", " Profile dùng nó làm source_profile (sẽ hỏng): {}.", deps.join(", ")));
        }
        let ctxs: Vec<&str> = s.contexts.iter().filter(|c| c.aws_profile.as_deref() == Some(name)).map(|c| c.name.as_str()).collect();
        if !ctxs.is_empty() {
            msg.push_str(&tr!(" Kube contexts using it: {}.", " Kube context đang dùng nó: {}.", ctxs.join(", ")));
        }
        if s.selected.as_deref() == Some(name) {
            msg.push_str(&tr!(" This is the selected profile; the env file will be deleted too.", " Đây là profile đang chọn, file env cũng sẽ bị xoá."));
        }
        msg
    }

    pub fn delete_profile(&self, name: &str) {
        match ops_aws::remove_profile(&self.paths.aws_config, &self.paths.aws_credentials, name) {
            Ok(r) if r.config_changed || r.credentials_changed => {
                if self.snapshot().selected.as_deref() == Some(name) {
                    if let Err(e) = envfile::clear_env(&self.paths.env_file) {
                        self.mutate(|s| s.error = Some(tr!("could not delete the env file: {e}", "không xoá được file env: {e}")));
                    }
                }
                self.refresh_all();
            }
            Ok(_) => self.mutate(|s| s.error = Some(tr!("profile {name} not found", "không tìm thấy profile {name}"))),
            Err(e) => self.mutate(|s| s.error = Some(tr!("delete profile: {e}", "xoá profile: {e}"))),
        }
    }

    /// Describes the effects of a rename, shown in the confirmation dialog.
    pub fn rename_warning(&self, old: &str) -> String {
        let s = self.snapshot();
        let cfg = std::fs::read_to_string(&self.paths.aws_config).unwrap_or_default();
        let mut msg = tr!(
            "Renames the section in {} and {}. Backups: *.ops-bak in the same folder.",
            "Đổi tên section trong {} và {}. Bản sao lưu: *.ops-bak cùng thư mục.",
            self.paths.aws_config.display(),
            self.paths.aws_credentials.display()
        );
        let deps = ops_aws::dependents_in(&cfg, old);
        if !deps.is_empty() {
            msg.push_str(&tr!(" source_profile will be updated in: {}.", " source_profile của các profile này sẽ được sửa theo: {}.", deps.join(", ")));
        }
        let tunnels: Vec<&str> = s
            .tunnels
            .iter()
            .filter(|(t, _)| matches!(&t.target, Target::Ssm { profile, .. } if profile == old))
            .map(|(t, _)| t.name.as_str())
            .collect();
        if !tunnels.is_empty() {
            msg.push_str(&tr!(" SSM tunnels using it will be updated (and stopped if running): {}.", " Tunnel SSM dùng nó sẽ được cập nhật (và dừng nếu đang chạy): {}.", tunnels.join(", ")));
        }
        let ctxs: Vec<&str> = s.contexts.iter().filter(|c| c.aws_profile.as_deref() == Some(old)).map(|c| c.name.as_str()).collect();
        if !ctxs.is_empty() {
            msg.push_str(&tr!(" These kube contexts still use the old name in ~/.kube/config and cannot log in until you edit it: {}.", " Kube context vẫn trỏ tới tên cũ trong ~/.kube/config và sẽ không đăng nhập được cho tới khi bạn sửa: {}.", ctxs.join(", ")));
        }
        if s.selected.as_deref() == Some(old) {
            msg.push_str(&tr!(" This is the selected profile; the env file will get the new name.", " Đây là profile đang chọn, file env sẽ ghi tên mới."));
        }
        msg
    }

    /// Rename a profile in config and credentials; update the selected profile and SSM tunnels that use it.
    pub fn rename_profile(&self, old: &str, new: &str) -> Result<(), String> {
        let new = new.trim();
        ops_aws::rename_profile(&self.paths.aws_config, &self.paths.aws_credentials, old, new)?;
        let mut result = Ok(());
        if self.snapshot().selected.as_deref() == Some(old) {
            match envfile::write_env(&self.paths.env_file, new) {
                Ok(()) => self.mutate(|s| s.selected = Some(new.to_string())),
                Err(e) => result = Err(tr!("renamed, but could not write the env file: {e}", "đã đổi tên nhưng không ghi được file env: {e}")),
            }
        }
        let mut specs = self.current_specs();
        let mut changed = false;
        for t in &mut specs {
            if let Target::Ssm { profile, .. } = &mut t.target {
                if profile == old {
                    self.tunnels.stop(&t.id);
                    *profile = new.to_string();
                    changed = true;
                }
            }
        }
        if changed {
            match self.persist_tunnels(&specs) {
                Ok(()) => {
                    self.mutate(|s| s.tunnels = specs.into_iter().map(|t| (t, TunnelStatus::Stopped)).collect());
                    self.refresh_tunnel_status();
                }
                Err(e) => result = Err(e),
            }
        }
        self.refresh_all();
        result
    }

    pub fn add_sso_profile(&self, spec: &ops_aws::SsoSpec) -> Result<(), String> {
        ops_aws::add_sso_profile(&self.paths.aws_config, &self.paths.aws_credentials, spec)?;
        self.refresh_all();
        Ok(())
    }

    pub fn add_static_profile(&self, name: &str, key_id: &str, secret: &str, region: &str) -> Result<(), String> {
        ops_aws::add_static_profile(&self.paths.aws_config, &self.paths.aws_credentials, name, key_id, secret, region)?;
        self.refresh_all();
        Ok(())
    }

    fn persist_tunnels(&self, specs: &[TunnelSpec]) -> Result<(), String> {
        ops_tunnel::save_specs(&self.paths.tunnels_file, specs).map_err(|e| tr!("could not save tunnels.json: {e}", "không lưu được tunnels.json: {e}"))
    }

    fn current_specs(&self) -> Vec<TunnelSpec> {
        self.snapshot().tunnels.into_iter().map(|(t, _)| t).collect()
    }

    /// Add (empty id) or edit a tunnel. Errors are returned for the form; a running tunnel is stopped when edited.
    pub fn save_tunnel(&self, mut spec: TunnelSpec) -> Result<(), String> {
        if spec.id.is_empty() {
            spec.id = ops_tunnel::new_id();
        }
        let mut specs = self.current_specs();
        let others: Vec<TunnelSpec> = specs.iter().filter(|t| t.id != spec.id).cloned().collect();
        ops_tunnel::validate(&spec, &others)?;
        self.tunnels.stop(&spec.id);
        match specs.iter_mut().find(|t| t.id == spec.id) {
            Some(old) => *old = spec.clone(),
            None => specs.push(spec.clone()),
        }
        self.persist_tunnels(&specs)?;
        self.mutate(|s| s.tunnels = specs.into_iter().map(|t| (t, TunnelStatus::Stopped)).collect());
        self.refresh_tunnel_status();
        Ok(())
    }

    /// Sync the displayed status with the manager (after saving or editing the list).
    fn refresh_tunnel_status(&self) {
        let mgr = self.tunnels.clone();
        self.mutate(|s| {
            for (t, st) in s.tunnels.iter_mut() {
                *st = mgr.status(&t.id);
            }
        });
    }

    pub fn delete_tunnel(&self, id: &str) {
        self.tunnels.stop(id);
        let specs: Vec<TunnelSpec> = self.current_specs().into_iter().filter(|t| t.id != id).collect();
        match self.persist_tunnels(&specs) {
            Ok(()) => self.mutate(|s| s.tunnels.retain(|(t, _)| t.id != id)),
            Err(e) => self.mutate(|s| s.error = Some(e)),
        }
    }

    pub fn start_tunnel(&self, id: &str) {
        let Some(spec) = self.current_specs().into_iter().find(|t| t.id == id) else { return };
        match self.tunnels.start(&spec) {
            Ok(()) => self.mutate(|s| s.error = None),
            Err(e) => self.mutate(|s| s.error = Some(e)),
        }
    }

    pub fn stop_tunnel(&self, id: &str) {
        self.tunnels.stop(id);
    }

    pub fn stop_all_tunnels(&self) {
        self.tunnels.stop_all();
    }

    pub fn set_default_context(&self, name: &str) {
        match ops_k8s::set_current_context(&self.paths.kubeconfig, name) {
            Ok(()) => self.mutate(|s| s.current_context = Some(name.to_string())),
            Err(e) => self.mutate(|s| s.error = Some(tr!("set context: {e}", "đặt context: {e}"))),
        }
    }

    /// Called periodically: only checks the selected profile, and only if it is auto-checkable.
    pub fn tick(&self) {
        let s = self.snapshot();
        if let Some(sel) = &s.selected {
            if s.profiles.iter().any(|(p, _)| &p.name == sel && p.kind.auto_checkable()) {
                self.check_profile(sel);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fx {
        _d: tempfile::TempDir,
        paths: Paths,
        calls: Arc<Mutex<Vec<String>>>,
        c: Controller,
        changes: Arc<AtomicUsize>,
    }

    fn fx(kube: &str) -> Fx {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        std::fs::write(
            r.join("config"),
            "[profile dev]\nregion=r\n[profile oauth]\nlogin_session=arn:x\n[profile rolep]\nrole_arn=arn:r\nsource_profile=dev\n",
        )
        .unwrap();
        std::fs::write(r.join("credentials"), "[dev]\naws_access_key_id=X\n").unwrap();
        std::fs::write(r.join("kube"), kube).unwrap();
        let paths = Paths {
            aws_config: r.join("config"),
            aws_credentials: r.join("credentials"),
            kubeconfig: r.join("kube"),
            env_file: r.join("cfg/ops/env"),
            tunnels_file: r.join("cfg/ops/tunnels.json"),
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let changes = Arc::new(AtomicUsize::new(0));
        let (c2, ch2) = (calls.clone(), changes.clone());
        let c = Controller::with_parts(
            paths.clone(),
            Arc::new(move |p: &Profile| {
                c2.lock().unwrap().push(p.name.clone());
                LoginStatus::LoggedIn { identity: "me".into() }
            }),
            Arc::new(|f| f()),
            Arc::new(move |_| {
                ch2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        Fx { _d: d, paths, calls, c, changes }
    }

    const KUBE: &str = "clusters:\n- name: a\n  cluster: {server: 'https://x'}\ncontexts:\n- name: a\n  context: {cluster: a, user: u}\n- name: b-prod\n  context: {cluster: a, user: u}\ncurrent-context: a\nusers:\n- name: u\n  user: {}\n";

    #[test]
    fn refresh_loads_and_checks_only_auto_checkable() {
        let f = fx(KUBE);
        f.c.refresh_all();
        let s = f.c.snapshot();
        assert_eq!(s.profiles.len(), 3);
        assert_eq!(s.contexts.len(), 2);
        assert_eq!(s.current_context.as_deref(), Some("a"));
        let mut calls = f.calls.lock().unwrap().clone();
        calls.sort();
        assert_eq!(calls, ["dev", "oauth"]); // rolep is not checked automatically
        assert!(matches!(s.status_of("dev"), Some(LoginStatus::LoggedIn { .. })));
        assert!(matches!(s.status_of("rolep"), Some(LoginStatus::Unknown)));
        assert!(f.changes.load(Ordering::SeqCst) > 0);
    }

    #[test]
    fn manual_check_works_for_role_profile() {
        let f = fx(KUBE);
        f.c.refresh_all();
        f.c.check_profile("rolep");
        assert!(matches!(f.c.snapshot().status_of("rolep"), Some(LoginStatus::LoggedIn { .. })));
    }

    #[test]
    fn select_writes_env_and_survives_refresh() {
        let f = fx(KUBE);
        f.c.refresh_all();
        f.c.select_profile("dev");
        assert_eq!(std::fs::read_to_string(&f.paths.env_file).unwrap(), "export AWS_PROFILE='dev'\n");
        assert_eq!(f.c.snapshot().selected.as_deref(), Some("dev"));
        f.c.refresh_all();
        assert_eq!(f.c.snapshot().selected.as_deref(), Some("dev"));
    }

    #[test]
    fn set_default_context_updates_file_and_state() {
        let f = fx(KUBE);
        f.c.refresh_all();
        f.c.set_default_context("b-prod");
        assert_eq!(f.c.snapshot().current_context.as_deref(), Some("b-prod"));
        assert_eq!(ops_k8s::load_kubeconfig(&f.paths.kubeconfig).unwrap().current.as_deref(), Some("b-prod"));
        f.c.set_default_context("zzz");
        assert!(f.c.snapshot().error.is_some());
    }

    #[test]
    fn tick_checks_only_selected_auto_checkable() {
        let f = fx(KUBE);
        f.c.refresh_all();
        f.c.select_profile("rolep");
        f.calls.lock().unwrap().clear();
        f.c.tick();
        assert!(f.calls.lock().unwrap().is_empty());
        f.c.select_profile("dev");
        f.calls.lock().unwrap().clear();
        f.c.tick();
        assert_eq!(*f.calls.lock().unwrap(), ["dev"]);
    }

    #[test]
    fn missing_everything_does_not_panic() {
        let d = tempfile::tempdir().unwrap();
        let p = Paths {
            aws_config: d.path().join("a"),
            aws_credentials: d.path().join("b"),
            kubeconfig: d.path().join("c"),
            env_file: d.path().join("e"),
            tunnels_file: d.path().join("t.json"),
        };
        let c = Controller::with_parts(p, Arc::new(|_| LoginStatus::Unknown), Arc::new(|f| f()), Arc::new(|_| {}));
        c.refresh_all();
        let s = c.snapshot();
        assert!(s.profiles.is_empty() && s.contexts.is_empty() && s.error.is_none());
    }

    #[test]
    fn stale_check_result_is_dropped_and_auto_checks_do_not_pile_up() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        std::fs::write(r.join("config"), "[profile dev]\nlogin_session=arn:x\n").unwrap();
        let paths = Paths {
            aws_config: r.join("config"),
            aws_credentials: r.join("nope"),
            kubeconfig: r.join("nope2"),
            env_file: r.join("env"),
            tunnels_file: r.join("tunnels.json"),
        };
        let queue: Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>> = Arc::new(Mutex::new(Vec::new()));
        let results = Arc::new(Mutex::new(vec![
            LoginStatus::Expired,                                   // first check (slow, stale)
            LoginStatus::LoggedIn { identity: "me".into() },        // manual check (newer)
        ]));
        let q2 = queue.clone();
        let rs = results.clone();
        let c = Controller::with_parts(
            paths,
            Arc::new(move |_| rs.lock().unwrap().remove(0)),
            Arc::new(move |f| q2.lock().unwrap().push(f)),
            Arc::new(|_| {}),
        );
        c.refresh_all(); // automatic: queues 1 check
        c.refresh_all(); // automatic again: skipped because one is running
        c.tick();        // no profile selected: does nothing
        assert_eq!(queue.lock().unwrap().len(), 1);
        c.check_profile("dev"); // manual: supersedes
        assert_eq!(queue.lock().unwrap().len(), 2);
        let mut tasks: Vec<_> = queue.lock().unwrap().drain(..).collect();
        // The older check runs first and gets Expired (remove(0)); the newer one gets LoggedIn afterwards.
        let newer = tasks.pop().unwrap();
        let older = tasks.pop().unwrap();
        older(); // the Expired result must be dropped because it is no longer the latest
        assert!(matches!(c.snapshot().status_of("dev"), Some(LoginStatus::Unknown)));
        newer();
        assert!(matches!(c.snapshot().status_of("dev"), Some(LoginStatus::LoggedIn { .. })));
    }

    #[test]
    fn version_increases_on_every_change() {
        let f = fx(KUBE);
        let v0 = f.c.snapshot().version;
        f.c.refresh_all();
        assert!(f.c.snapshot().version > v0);
    }

    #[test]
    fn login_runs_then_rechecks_and_reports_failure() {
        let f = fx(KUBE);
        let ran = Arc::new(Mutex::new(Vec::new()));
        let r2 = ran.clone();
        let c = f.c.clone().with_login(Arc::new(move |p| {
            r2.lock().unwrap().push(p.name.clone());
            Err(ops_core::Error::Command("boom".into()))
        }));
        c.refresh_all();
        f.calls.lock().unwrap().clear();
        c.login_profile("oauth");
        assert_eq!(*ran.lock().unwrap(), ["oauth"]);
        assert!(c.snapshot().error.unwrap().contains("boom"));
        assert_eq!(*f.calls.lock().unwrap(), ["oauth"]); // checked again after login
    }

    #[test]
    fn reload_files_only_notifies_on_real_change() {
        let f = fx(KUBE);
        f.c.refresh_all();
        let n = f.changes.load(Ordering::SeqCst);
        f.c.reload_files();
        assert_eq!(f.changes.load(Ordering::SeqCst), n, "không đổi thì không báo UI");
        // another tool changes current-context
        ops_k8s::set_current_context(&f.paths.kubeconfig, "b-prod").unwrap();
        f.c.reload_files();
        assert_eq!(f.c.snapshot().current_context.as_deref(), Some("b-prod"));
        assert!(f.changes.load(Ordering::SeqCst) > n);
    }

    #[test]
    fn delete_profile_removes_keys_backs_up_clears_env_and_refreshes() {
        let f = fx(KUBE);
        f.c.refresh_all();
        f.c.select_profile("dev");
        let w = f.c.delete_warning("dev");
        assert!(w.contains("rolep") && w.contains("access key") && w.contains("selected profile"), "{w}");
        f.c.delete_profile("dev");
        let s = f.c.snapshot();
        assert!(s.profiles.iter().all(|(p, _)| p.name != "dev"));
        assert_eq!(s.selected, None);
        assert!(!f.paths.env_file.exists());
        assert!(!std::fs::read_to_string(&f.paths.aws_credentials).unwrap().contains("[dev]"));
        assert!(ops_aws::backup_path(&f.paths.aws_credentials).exists());
    }

    #[test]
    fn delete_unknown_profile_reports_error_and_changes_nothing() {
        let f = fx(KUBE);
        f.c.refresh_all();
        let before = std::fs::read_to_string(&f.paths.aws_config).unwrap();
        f.c.delete_profile("nope");
        assert!(f.c.snapshot().error.unwrap().contains("nope"));
        assert_eq!(std::fs::read_to_string(&f.paths.aws_config).unwrap(), before);
    }

    fn tspec(name: &str, local: u16) -> TunnelSpec {
        TunnelSpec {
            id: String::new(),
            name: name.into(),
            target: ops_tunnel::Target::Kube {
                context: None,
                namespace: "app".into(),
                kind: ops_tunnel::Kind::Svc,
                resource: "postgres".into(),
            },
            local_port: local,
            remote_port: 5432,
        }
    }

    fn fake_kubectl(dir: &std::path::Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("kubectl");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn free_port() -> u16 {
        ops_tunnel::bind_local(0).unwrap().local_addr().unwrap().port()
    }

    #[test]
    fn tunnel_save_edit_port_persist_and_validate() {
        let f = fx(KUBE);
        f.c.refresh_all();
        let p = free_port();
        f.c.save_tunnel(tspec("db", p)).unwrap();
        let s = f.c.snapshot();
        assert_eq!(s.tunnels.len(), 1);
        let id = s.tunnels[0].0.id.clone();
        assert!(!id.is_empty());
        // duplicate name / port is rejected and the list is unchanged
        assert!(f.c.save_tunnel(tspec("db", free_port())).is_err());
        assert!(f.c.save_tunnel(tspec("cache", p)).is_err());
        assert_eq!(f.c.snapshot().tunnels.len(), 1);
        // changing its own port (same id) is allowed
        let mut edit = f.c.snapshot().tunnels[0].0.clone();
        edit.local_port = free_port();
        let new_port = edit.local_port;
        f.c.save_tunnel(edit).unwrap();
        assert_eq!(f.c.snapshot().tunnels[0].0.local_port, new_port);
        // saved to disk and loadable again
        let on_disk = ops_tunnel::load_specs(&f.paths.tunnels_file).unwrap();
        assert_eq!(on_disk.len(), 1);
        assert_eq!(on_disk[0].id, id);
        f.c.refresh_all();
        assert_eq!(f.c.snapshot().tunnels[0].0.local_port, new_port);
        f.c.delete_tunnel(&id);
        assert!(f.c.snapshot().tunnels.is_empty());
        assert!(ops_tunnel::load_specs(&f.paths.tunnels_file).unwrap().is_empty());
    }

    #[test]
    fn tunnel_start_stop_and_failure_surface_in_state() {
        let d = tempfile::tempdir().unwrap();
        let f = fx(KUBE);
        let ok = fake_kubectl(d.path(), "echo 'Forwarding from 127.0.0.1:1 -> 2'\nsleep 30");
        let c = f.c.clone().with_kubectl(&ok);
        c.refresh_all();
        c.save_tunnel(tspec("db", free_port())).unwrap();
        let id = c.snapshot().tunnels[0].0.id.clone();
        c.start_tunnel(&id);
        let t = std::time::Instant::now();
        while c.snapshot().tunnels[0].1 != TunnelStatus::Running && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(c.snapshot().tunnels[0].1, TunnelStatus::Running);
        c.stop_tunnel(&id);
        assert_eq!(c.snapshot().tunnels[0].1, TunnelStatus::Stopped);

        // busy port -> the error shows in state.error and nothing runs
        let l = ops_tunnel::bind_local(0).unwrap();
        let busy = l.local_addr().unwrap().port();
        let mut s2 = c.snapshot().tunnels[0].0.clone();
        s2.local_port = busy;
        c.save_tunnel(s2).unwrap();
        c.start_tunnel(&id);
        assert!(c.snapshot().error.unwrap().contains("in use"));
        assert_eq!(c.snapshot().tunnels[0].1, TunnelStatus::Stopped);
    }

    #[test]
    fn editing_running_tunnel_stops_it() {
        let d = tempfile::tempdir().unwrap();
        let f = fx(KUBE);
        let ok = fake_kubectl(d.path(), "echo 'Forwarding from x'\nsleep 30");
        let c = f.c.clone().with_kubectl(&ok);
        c.refresh_all();
        c.save_tunnel(tspec("db", free_port())).unwrap();
        let id = c.snapshot().tunnels[0].0.id.clone();
        c.start_tunnel(&id);
        let mut e = c.snapshot().tunnels[0].0.clone();
        e.local_port = free_port();
        c.save_tunnel(e).unwrap();
        assert_eq!(c.snapshot().tunnels[0].1, TunnelStatus::Stopped);
    }

    #[test]
    fn ssm_tunnel_is_validated_saved_and_persisted() {
        let f = fx(KUBE);
        f.c.refresh_all();
        let mut s = tspec("rds", free_port());
        s.target = ops_tunnel::Target::Ssm {
            profile: "dev".into(),
            region: "ap-northeast-1".into(),
            instance_id: "i-0abc123".into(),
            instance_name: "bastion".into(),
            host: "db.x.rds.amazonaws.com".into(),
        };
        f.c.save_tunnel(s.clone()).unwrap();
        assert!(f.c.snapshot().tunnels[0].0.is_ssm());
        let mut bad = s.clone();
        bad.name = "rds2".into();
        bad.local_port = free_port();
        if let ops_tunnel::Target::Ssm { instance_id, .. } = &mut bad.target {
            *instance_id = "bastion".into();
        }
        assert!(f.c.save_tunnel(bad).unwrap_err().contains("instance ID"));
        assert!(ops_tunnel::load_specs(&f.paths.tunnels_file).unwrap()[0].is_ssm());
    }

    #[test]
    fn rename_profile_updates_files_selection_env_and_ssm_tunnels() {
        let f = fx(KUBE);
        f.c.refresh_all();
        f.c.select_profile("dev");
        let mut t = tspec("rds", free_port());
        t.target = ops_tunnel::Target::Ssm {
            profile: "dev".into(),
            region: "r".into(),
            instance_id: "i-0abc123".into(),
            instance_name: "".into(),
            host: "db.example.com".into(),
        };
        f.c.save_tunnel(t).unwrap();
        assert!(f.c.rename_warning("dev").contains("rds") && f.c.rename_warning("dev").contains("rolep"));

        f.c.rename_profile("dev", "prod-main").unwrap();
        let s = f.c.snapshot();
        let names: Vec<&str> = s.profiles.iter().map(|(p, _)| p.name.as_str()).collect();
        assert!(names.contains(&"prod-main") && !names.contains(&"dev"));
        assert_eq!(s.selected.as_deref(), Some("prod-main"));
        assert!(std::fs::read_to_string(&f.paths.env_file).unwrap().contains("prod-main"));
        assert!(std::fs::read_to_string(&f.paths.aws_config).unwrap().contains("source_profile = prod-main"));
        assert!(matches!(&s.tunnels[0].0.target, ops_tunnel::Target::Ssm { profile, .. } if profile == "prod-main"));
        assert!(matches!(&ops_tunnel::load_specs(&f.paths.tunnels_file).unwrap()[0].target, ops_tunnel::Target::Ssm { profile, .. } if profile == "prod-main"));

        assert!(f.c.rename_profile("prod-main", "oauth").unwrap_err().contains("already exists"));
    }

    #[test]
    fn add_profiles_appear_in_the_list_and_secret_stays_out_of_state() {
        let f = fx(KUBE);
        f.c.refresh_all();
        f.c.add_static_profile("ci", "AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "ap-northeast-1").unwrap();
        let spec = ops_aws::SsoSpec {
            name: "corp",
            start_url: "https://corp.awsapps.com/start",
            sso_region: "ap-northeast-1",
            account_id: "123456789012",
            role_name: "Admin",
            region: "",
        };
        f.c.add_sso_profile(&spec).unwrap();
        let s = f.c.snapshot();
        let kinds: Vec<(String, ops_aws::ProfileKind)> = s.profiles.iter().map(|(p, _)| (p.name.clone(), p.kind)).collect();
        assert!(kinds.contains(&("ci".into(), ops_aws::ProfileKind::Static)));
        assert!(kinds.contains(&("corp".into(), ops_aws::ProfileKind::Sso)));
        assert!(!format!("{:?}", s.profiles).contains("EXAMPLEKEY"));
        assert!(f.c.add_sso_profile(&spec).unwrap_err().contains("already exists"));
    }
}

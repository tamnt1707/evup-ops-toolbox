use crate::{envfile, AppState, Paths};
use ops_aws::{LoginStatus, Profile};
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
    /// Mỗi profile: (thế hệ check mới nhất, số check đang chạy).
    checks: Arc<Mutex<HashMap<String, (u64, usize)>>>,
    login: Login,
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

    /// Cho phép tiêm checker/spawner (test chạy đồng bộ, không gọi `aws` thật).
    pub fn with_parts(paths: Paths, checker: Checker, spawner: Spawner, on_change: OnChange) -> Self {
        Controller {
            paths,
            state: Arc::new(Mutex::new(AppState::default())),
            checker,
            spawner,
            on_change,
            checks: Arc::new(Mutex::new(HashMap::new())),
            login: Arc::new(ops_aws::run_login),
        }
    }

    /// Thay cách đăng nhập (test không gọi `aws` thật).
    pub fn with_login(mut self, login: Login) -> Self {
        self.login = login;
        self
    }

    pub fn snapshot(&self) -> AppState {
        self.state.lock().unwrap().clone()
    }

    fn mutate(&self, f: impl FnOnce(&mut AppState)) {
        let snap = {
            let mut s = self.state.lock().unwrap();
            f(&mut s);
            s.version += 1;
            s.clone()
        };
        (self.on_change)(snap);
    }

    /// Nạp lại profile + context; check login các profile auto-check được.
    pub fn refresh_all(&self) {
        let profiles = ops_aws::load_profiles(&self.paths.aws_config, &self.paths.aws_credentials);
        let kube = ops_k8s::load_kubeconfig(&self.paths.kubeconfig);
        let selected = envfile::read_env(&self.paths.env_file);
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

    /// Kiểm tra thủ công một profile (mọi loại), chạy nền; luôn thay thế kết quả cũ hơn.
    pub fn check_profile(&self, name: &str) {
        self.start_check(name, true);
    }

    /// `force=false` (tự động): bỏ qua nếu profile đang có check chạy, tránh dồn tiến trình `aws`.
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
            Err(e) => self.mutate(|s| s.error = Some(format!("không ghi được file env: {e}"))),
        }
        self.check_profile(name);
    }

    /// Đăng nhập chạy nền; xong (kể cả lỗi) thì tự kiểm tra lại trạng thái.
    pub fn login_profile(&self, name: &str) {
        let Some(p) = self.snapshot().profiles.into_iter().map(|(p, _)| p).find(|p| p.name == name) else {
            return;
        };
        let this = self.clone();
        (self.spawner)(Box::new(move || {
            if let Err(e) = (this.login)(&p) {
                this.mutate(|s| s.error = Some(format!("đăng nhập: {e}")));
            }
            this.check_profile(&p.name);
        }));
    }

    /// Nạp lại file cấu hình cục bộ (không gọi `aws`); chỉ báo UI khi có gì đổi.
    /// Dùng để bắt thay đổi do công cụ khác (kubectx, aws configure...) mà không cần sự kiện focus.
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
        // Thay đổi thật: nạp lại đầy đủ (giữ trạng thái login cũ; profile mới được check).
        self.refresh_all();
    }

    /// Nội dung cảnh báo cho hộp xác nhận xoá profile.
    pub fn delete_warning(&self, name: &str) -> String {
        let s = self.snapshot();
        let cfg = std::fs::read_to_string(&self.paths.aws_config).unwrap_or_default();
        let mut msg = format!(
            "Xoá profile \"{name}\" khỏi {} và {}, kể cả access key. Bản sao lưu: *.ops-bak cùng thư mục.",
            self.paths.aws_config.display(),
            self.paths.aws_credentials.display()
        );
        let deps = ops_aws::dependents_in(&cfg, name);
        if !deps.is_empty() {
            msg.push_str(&format!(" Profile dùng nó làm source_profile (sẽ hỏng): {}.", deps.join(", ")));
        }
        let ctxs: Vec<&str> = s.contexts.iter().filter(|c| c.aws_profile.as_deref() == Some(name)).map(|c| c.name.as_str()).collect();
        if !ctxs.is_empty() {
            msg.push_str(&format!(" Kube context đang dùng nó: {}.", ctxs.join(", ")));
        }
        if s.selected.as_deref() == Some(name) {
            msg.push_str(" Đây là profile đang chọn, file env cũng sẽ bị xoá.");
        }
        msg
    }

    pub fn delete_profile(&self, name: &str) {
        match ops_aws::remove_profile(&self.paths.aws_config, &self.paths.aws_credentials, name) {
            Ok(r) if r.config_changed || r.credentials_changed => {
                if self.snapshot().selected.as_deref() == Some(name) {
                    if let Err(e) = envfile::clear_env(&self.paths.env_file) {
                        self.mutate(|s| s.error = Some(format!("không xoá được file env: {e}")));
                    }
                }
                self.refresh_all();
            }
            Ok(_) => self.mutate(|s| s.error = Some(format!("không tìm thấy profile {name}"))),
            Err(e) => self.mutate(|s| s.error = Some(format!("xoá profile: {e}"))),
        }
    }

    pub fn set_default_context(&self, name: &str) {
        match ops_k8s::set_current_context(&self.paths.kubeconfig, name) {
            Ok(()) => self.mutate(|s| s.current_context = Some(name.to_string())),
            Err(e) => self.mutate(|s| s.error = Some(format!("đặt context: {e}"))),
        }
    }

    /// Gọi định kỳ: chỉ check profile đang chọn nếu auto-check được.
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
        assert_eq!(calls, ["dev", "oauth"]); // rolep không bị tự check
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
        };
        let queue: Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>> = Arc::new(Mutex::new(Vec::new()));
        let results = Arc::new(Mutex::new(vec![
            LoginStatus::Expired,                                   // check đầu (chậm, cũ)
            LoginStatus::LoggedIn { identity: "me".into() },        // check thủ công (mới)
        ]));
        let q2 = queue.clone();
        let rs = results.clone();
        let c = Controller::with_parts(
            paths,
            Arc::new(move |_| rs.lock().unwrap().remove(0)),
            Arc::new(move |f| q2.lock().unwrap().push(f)),
            Arc::new(|_| {}),
        );
        c.refresh_all(); // tự động: xếp 1 check
        c.refresh_all(); // tự động lần nữa: bị bỏ qua vì đang chạy
        c.tick();        // chưa chọn profile nào: không làm gì
        assert_eq!(queue.lock().unwrap().len(), 1);
        c.check_profile("dev"); // thủ công: thay thế
        assert_eq!(queue.lock().unwrap().len(), 2);
        let mut tasks: Vec<_> = queue.lock().unwrap().drain(..).collect();
        // Check cũ chạy trước và nhận Expired (remove(0)), check mới nhận LoggedIn sau đó.
        let newer = tasks.pop().unwrap();
        let older = tasks.pop().unwrap();
        older(); // kết quả Expired phải bị bỏ vì không còn là mới nhất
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
        assert_eq!(*f.calls.lock().unwrap(), ["oauth"]); // tự check lại sau đăng nhập
    }

    #[test]
    fn reload_files_only_notifies_on_real_change() {
        let f = fx(KUBE);
        f.c.refresh_all();
        let n = f.changes.load(Ordering::SeqCst);
        f.c.reload_files();
        assert_eq!(f.changes.load(Ordering::SeqCst), n, "không đổi thì không báo UI");
        // công cụ khác đổi current-context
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
        assert!(w.contains("rolep") && w.contains("access key") && w.contains("đang chọn"), "{w}");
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
}

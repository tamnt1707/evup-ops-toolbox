use ops_app::{AppState, Controller, Paths};
use ops_aws::{LoginStatus, ProfileKind};
use ops_tunnel::{Kind, TunnelSpec, TunnelStatus};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::time::Duration;

slint::include_modules!();

/// Version snapshot mới nhất đã hiển thị; snapshot cũ đến muộn bị bỏ.
static LAST_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn status_code(s: Option<&LoginStatus>) -> (i32, String) {
    match s {
        Some(LoginStatus::LoggedIn { identity }) => (1, identity.rsplit(':').next().unwrap_or(identity).to_string()),
        Some(LoginStatus::Expired) => (2, "hết hạn".into()),
        Some(LoginStatus::Error(e)) => (3, e.lines().next().unwrap_or("").trim_start_matches("aws: ").trim_start_matches("[ERROR]: ").chars().take(60).collect()),
        _ => (0, String::new()),
    }
}

fn kind_label(k: ProfileKind) -> &'static str {
    match k {
        ProfileKind::Static => "key",
        ProfileKind::Sso => "SSO",
        ProfileKind::LoginSession => "aws login",
        ProfileKind::Role => "role",
        ProfileKind::Other => "khác",
    }
}

fn short_name(n: &str) -> String {
    n.rsplit_once("cluster/").map(|(_, s)| s.to_string()).unwrap_or_else(|| n.to_string())
}

fn push_state(ui: &AppWindow, s: &AppState, hint: &str) {
    let profiles: Vec<ProfileRow> = s
        .profiles
        .iter()
        .map(|(p, st)| {
            let (code, detail) = status_code(Some(st));
            let mut meta = kind_label(p.kind).to_string();
            if let Some(r) = &p.region {
                meta.push_str(&format!("  ·  {r}"));
            }
            ProfileRow {
                name: p.name.clone().into(),
                meta: meta.into(),
                status: code,
                detail: detail.into(),
                selected: s.selected.as_deref() == Some(&p.name),
                can_login: ops_aws::login_command(p).is_some(),
            }
        })
        .collect();
    let contexts: Vec<ContextRow> = s
        .contexts
        .iter()
        .map(|c| ContextRow {
            name: c.name.clone().into(),
            short_name: short_name(&c.name).into(),
            is_eks: c.is_eks,
            is_prod: c.is_prod,
            current: s.current_context.as_deref() == Some(&c.name),
            profile: c.aws_profile.clone().unwrap_or_default().into(),
            profile_status: c.aws_profile.as_deref().map(|p| status_code(s.status_of(p)).0).unwrap_or(0),
        })
        .collect();
    let tunnels: Vec<TunnelRow> = s
        .tunnels
        .iter()
        .map(|(t, st)| {
            let ctx = t.context.as_deref().map(short_name).unwrap_or_else(|| "context mặc định".into());
            let (code, detail) = match st {
                TunnelStatus::Stopped => (0, String::new()),
                TunnelStatus::Running => (1, String::new()),
                TunnelStatus::Failed(e) => (2, e.chars().take(120).collect()),
                TunnelStatus::Starting => (3, String::new()),
            };
            TunnelRow {
                id: t.id.clone().into(),
                name: t.name.clone().into(),
                summary: format!("{ctx}  ·  {}  ·  {}/{}", t.namespace, t.kind.as_str(), t.resource).into(),
                ports: format!("127.0.0.1:{} → {}", t.local_port, t.remote_port).into(),
                status: code,
                detail: detail.into(),
            }
        })
        .collect();
    let mut ctx_opts: Vec<SharedString> = vec!["Context mặc định hiện tại".into()];
    ctx_opts.extend(s.contexts.iter().map(|c| SharedString::from(short_name(&c.name))));
    ui.set_tunnels(ModelRc::new(VecModel::from(tunnels)));
    ui.set_context_options(ModelRc::new(VecModel::from(ctx_opts)));
    ui.set_profiles(ModelRc::new(VecModel::from(profiles)));
    ui.set_contexts(ModelRc::new(VecModel::from(contexts)));
    ui.set_error(s.error.clone().unwrap_or_default().into());
    ui.set_hint(SharedString::from(hint));
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    let paths = Paths::default_home();
    let hint = ops_app::envfile::source_hint(&paths.env_file);

    let weak = ui.as_weak();
    let h = hint.clone();
    let ctl = Controller::new(paths, move |s| {
        let h = h.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if s.version >= LAST_VERSION.load(std::sync::atomic::Ordering::SeqCst) {
                LAST_VERSION.store(s.version, std::sync::atomic::Ordering::SeqCst);
                push_state(&ui, &s, &h);
            }
        });
    });

    macro_rules! wire {
        ($method:ident, $cb:ident) => {{
            let c = ctl.clone();
            ui.$cb(move |n| c.$method(&n));
        }};
    }
    wire!(select_profile, on_use_profile);
    wire!(check_profile, on_check);
    wire!(login_profile, on_login);
    wire!(set_default_context, on_set_default);
    wire!(delete_profile, on_delete_profile);
    {
        let c = ctl.clone();
        let weak = ui.as_weak();
        ui.on_request_delete(move |n| {
            if let Some(ui) = weak.upgrade() {
                ui.set_delete_warning(c.delete_warning(&n).into());
                ui.set_delete_name(n);
            }
        });
    }
    {
        let c = ctl.clone();
        ui.on_refresh(move || {
            let c = c.clone();
            std::thread::spawn(move || c.refresh_all());
        });
    }
    {
        let h = hint.clone();
        ui.on_copy_hint(move || {
            use std::io::Write;
            if let Ok(mut ch) = std::process::Command::new("pbcopy").stdin(std::process::Stdio::piped()).spawn() {
                if let Some(mut i) = ch.stdin.take() {
                    let _ = i.write_all(h.as_bytes());
                }
                let _ = ch.wait();
            }
        });
    }

    // --- Tunnel ---
    {
        let weak = ui.as_weak();
        ui.on_new_tunnel(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_form_id("".into());
                ui.set_form_name("".into());
                ui.set_form_ctx_index(0);
                ui.set_form_ns("default".into());
                ui.set_form_kind_index(0);
                ui.set_form_resource("".into());
                ui.set_form_local("".into());
                ui.set_form_remote("".into());
                ui.set_form_error("".into());
                ui.set_form_open(true);
            }
        });
    }
    {
        let (c, weak) = (ctl.clone(), ui.as_weak());
        ui.on_edit_tunnel(move |id| {
            let s = c.snapshot();
            let (Some(ui), Some((t, _))) = (weak.upgrade(), s.tunnels.iter().find(|(t, _)| t.id == id.as_str())) else {
                return;
            };
            let ctx_idx = t
                .context
                .as_ref()
                .and_then(|n| s.contexts.iter().position(|c| &c.name == n))
                .map(|i| i as i32 + 1)
                .unwrap_or(0);
            ui.set_form_id(t.id.clone().into());
            ui.set_form_name(t.name.clone().into());
            ui.set_form_ctx_index(ctx_idx);
            ui.set_form_ns(t.namespace.clone().into());
            ui.set_form_kind_index(if t.kind == Kind::Pod { 1 } else { 0 });
            ui.set_form_resource(t.resource.clone().into());
            ui.set_form_local(t.local_port.to_string().into());
            ui.set_form_remote(t.remote_port.to_string().into());
            ui.set_form_error("".into());
            ui.set_form_open(true);
        });
    }
    {
        let (c, weak) = (ctl.clone(), ui.as_weak());
        ui.on_save_tunnel(move |id, name, ctx, ns, kind, resource, local, remote| {
            let Some(ui) = weak.upgrade() else { return };
            // Chỉ nhập một cổng thì dùng cho cả hai (phổ biến nhất: local = đích).
            let (local, remote) = match (local.trim().is_empty(), remote.trim().is_empty()) {
                (true, false) => (remote.clone(), remote),
                (false, true) => (local.clone(), local),
                _ => (local, remote),
            };
            let result = (|| {
                let local_port = ops_tunnel::parse_port(&local, "Cổng local")?;
                let remote_port = ops_tunnel::parse_port(&remote, "Cổng đích")?;
                let contexts = c.snapshot().contexts;
                let context = (ctx > 0).then(|| contexts.get(ctx as usize - 1).map(|x| x.name.clone())).flatten();
                c.save_tunnel(TunnelSpec {
                    id: id.to_string(),
                    name: name.trim().to_string(),
                    context,
                    namespace: ns.trim().to_string(),
                    kind: if kind == 1 { Kind::Pod } else { Kind::Svc },
                    resource: resource.trim().to_string(),
                    local_port,
                    remote_port,
                })
            })();
            match result {
                Ok(()) => {
                    ui.set_form_error("".into());
                    ui.set_form_open(false);
                }
                Err(e) => ui.set_form_error(e.into()),
            }
        });
    }
    wire!(start_tunnel, on_start_tunnel);
    wire!(stop_tunnel, on_stop_tunnel);
    wire!(delete_tunnel, on_delete_tunnel);

    // Nạp lần đầu + tick 60s (chỉ check profile đang chọn nếu auto-check được).
    {
        let c = ctl.clone();
        std::thread::spawn(move || c.refresh_all());
    }
    let timer = slint::Timer::default();
    {
        let c = ctl.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(60), move || {
            let c = c.clone();
            std::thread::spawn(move || c.tick());
        });
    }

    // Thay thế sự kiện focus (Slint không có): 5s đọc lại file cấu hình cục bộ, không gọi `aws`.
    let watch = slint::Timer::default();
    {
        let c = ctl.clone();
        watch.start(slint::TimerMode::Repeated, Duration::from_secs(5), move || {
            let c = c.clone();
            std::thread::spawn(move || c.reload_files());
        });
    }

    let result = ui.run();
    ctl.stop_all_tunnels();
    result
}

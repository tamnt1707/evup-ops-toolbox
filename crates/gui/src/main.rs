use ops_core::tr;
use ops_app::{AppState, Controller, Paths};
use ops_aws::{LoginStatus, ProfileKind};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

mod cloud;
mod language;
mod theme;
mod profiles;
mod tunnels;
use std::time::Duration;

slint::include_modules!();

/// Latest snapshot version shown; late, older snapshots are dropped.
static LAST_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn status_code(s: Option<&LoginStatus>) -> (i32, String) {
    match s {
        Some(LoginStatus::LoggedIn { identity }) => (1, identity.rsplit(':').next().unwrap_or(identity).to_string()),
        Some(LoginStatus::Expired) => (2, tr!("expired", "hết hạn")),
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
        ProfileKind::Other => if ops_core::i18n::is_vi() { "khác" } else { "other" },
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
    tunnels::push(ui, s);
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
            // The first clipboard tool that exists: macOS, Wayland, then X11.
            let tools: [&[&str]; 4] = [&["pbcopy"], &["wl-copy"], &["xclip", "-selection", "clipboard"], &["xsel", "-ib"]];
            for tool in tools {
                let spawned = std::process::Command::new(tool[0]).args(&tool[1..]).stdin(std::process::Stdio::piped()).spawn();
                let Ok(mut ch) = spawned else { continue };
                if let Some(mut i) = ch.stdin.take() {
                    let _ = i.write_all(h.as_bytes());
                }
                let _ = ch.wait();
                break;
            }
        });
    }


    profiles::wire(&ui, &ctl);
    cloud::wire(&ui);
    language::wire(&ui, &ctl, hint.clone());
    theme::wire(&ui);
    tunnels::wire(&ui, &ctl);

    // Initial load + 60s tick (only checks the selected profile if it is auto-checkable).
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

    // Stands in for a focus event (Slint has none): re-read local config files every 5s, without calling `aws`.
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

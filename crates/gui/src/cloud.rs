//! Cloudflare page: connects `CloudForm` (Slint global) to `ops_app::cloud`. Network calls run on background threads.
use crate::{AppWindow, CloudBar, CloudChart, CloudForm, CloudRow, CloudSection, CloudTile};
use ops_app::cloud::{Cloud, Connect, Overview};
use ops_app::dashboard;
use ops_cloudflare::{Kind, Row, Tool};
use ops_core::OnLine;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

/// Sequence number of the latest load; older results are dropped.
static LOAD_GEN: AtomicU64 = AtomicU64::new(0);
static DNS_GEN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static ACCOUNT_IDS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn rows(v: Vec<Row>) -> ModelRc<CloudRow> {
    let v: Vec<CloudRow> = v.into_iter().map(|r| CloudRow { id: r.id.into(), title: r.title.into(), detail: r.detail.into() }).collect();
    ModelRc::new(VecModel::from(v))
}

fn chart_model(c: dashboard::Chart) -> CloudChart {
    let bars: Vec<CloudBar> =
        c.bars.into_iter().map(|b| CloudBar { label: b.label.into(), value: b.value.into(), ratio: b.ratio, peak: b.peak }).collect();
    CloudChart { title: c.title.into(), error: c.error.into(), bars: ModelRc::new(VecModel::from(bars)), horizontal: c.horizontal, bad: c.bad }
}

fn dashboard_models(ui: &AppWindow, stats: &ops_cloudflare::Stats) {
    let g = ui.global::<CloudForm>();
    let tiles: Vec<CloudTile> = dashboard::tiles(stats)
        .into_iter()
        .map(|t| CloudTile { label: t.label.into(), value: t.value.into(), note: t.note.into() })
        .collect();
    let charts: Vec<CloudChart> = dashboard::charts(stats).into_iter().map(chart_model).collect();
    g.set_tiles(ModelRc::new(VecModel::from(tiles)));
    g.set_charts(ModelRc::new(VecModel::from(charts)));
}

fn show(ui: &AppWindow, o: Option<Overview>) {
    let g = ui.global::<CloudForm>();
    let Some(o) = o else {
        g.set_connected(false);
        g.set_sections(ModelRc::new(VecModel::from(Vec::<CloudSection>::new())));
        return;
    };
    let names: Vec<SharedString> = o.accounts.iter().map(|a| a.name.as_str().into()).collect();
    let index = o.accounts.iter().position(|a| a.id == o.account_id).unwrap_or(0);
    ACCOUNT_IDS.with(|ids| *ids.borrow_mut() = o.accounts.iter().map(|a| a.id.clone()).collect());
    g.set_accounts(ModelRc::new(VecModel::from(names)));
    g.set_account_index(index as i32);
    g.set_auth(o.auth.name().into());
    dashboard_models(ui, &o.stats);
    let charts = dashboard::charts(&o.stats);
    let sections: Vec<CloudSection> = o
        .sections
        .into_iter()
        .map(|s| {
            let zones = s.kind == Kind::Zones;
            let own: Vec<CloudChart> = charts.iter().filter(|c| c.service == s.kind).cloned().map(chart_model).collect();
            let (title, error, list) = match s.rows {
                Ok(list) => (format!("{}  ·  {}", s.kind.title(), list.len()), String::new(), list),
                Err(e) => (s.kind.title().to_string(), e, Vec::new()),
            };
            CloudSection {
                name: s.kind.title().into(),
                title: title.into(),
                error: error.into(),
                zones,
                rows: rows(list),
                charts: ModelRc::new(VecModel::from(own)),
            }
        })
        .collect();
    g.set_sections(ModelRc::new(VecModel::from(sections)));
    g.set_connected(true);
}

/// Run `job` and then reload the whole page for the selected account.
fn refresh(ui: &AppWindow, cloud: &Cloud, job: impl FnOnce(&Cloud) -> Result<(), String> + Send + 'static) {
    let g = ui.global::<CloudForm>();
    g.set_busy(true);
    g.set_error("".into());
    let account = ACCOUNT_IDS.with(|ids| ids.borrow().get(g.get_account_index().max(0) as usize).cloned()).unwrap_or_default();
    let gen = LOAD_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let (weak, cloud) = (ui.as_weak(), cloud.clone());
    std::thread::spawn(move || {
        let out = job(&cloud).and_then(|()| cloud.overview(&account));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if LOAD_GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            let g = ui.global::<CloudForm>();
            g.set_busy(false);
            match out {
                Ok(o) => show(&ui, o),
                Err(e) => g.set_error(e.into()),
            }
        });
    });
}

/// Shows a tool's output as it arrives (login link, one-time code, install progress).
fn log_to(ui: &AppWindow) -> OnLine {
    let weak = ui.as_weak();
    std::sync::Arc::new(move |line: &str| {
        let line = plain(line);
        if line.is_empty() {
            return;
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let g = ui.global::<CloudForm>();
            let all = format!("{}{line}\n", g.get_cli_log());
            // keep the last few lines
            let lines: Vec<&str> = all.lines().collect();
            let tail = lines[lines.len().saturating_sub(8)..].join("\n");
            g.set_cli_log(format!("{tail}\n").into());
        });
    })
}

/// Drop terminal colour codes and control characters.
fn plain(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.find(|c| c.is_ascii_alphabetic());
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Connect through a command line tool, installing it first when asked to.
fn use_tool(ui: &AppWindow, cloud: &Cloud, name: &str, install: bool) {
    let Some(tool) = Tool::from_name(name) else { return };
    let g = ui.global::<CloudForm>();
    if g.get_busy() {
        return;
    }
    g.set_cli_log("".into());
    g.set_cli_missing("".into());
    let (log, weak) = (log_to(ui), ui.as_weak());
    refresh(ui, cloud, move |c| {
        if install {
            c.install(tool, log.clone())?;
        }
        if c.connect(tool, log)? == Connect::Missing(tool) {
            let _ = weak.upgrade_in_event_loop(move |ui| ui.global::<CloudForm>().set_cli_missing(tool.name().into()));
        }
        Ok(())
    });
}

pub fn wire(ui: &AppWindow) {
    ui.global::<CloudForm>().set_keychain(cfg!(target_os = "macos"));
    let cloud = Cloud::default();
    let g = ui.global::<CloudForm>();
    macro_rules! on {
        ($setter:ident, |$ui:ident, $c:ident| $body:expr) => {{
            let (c, w) = (cloud.clone(), ui.as_weak());
            g.$setter(move || {
                if let Some($ui) = w.upgrade() {
                    let $c = &c;
                    $body;
                }
            });
        }};
    }
    // Opening the page: load only if empty (Keychain and API are read only when the user visits this page).
    on!(on_load, |ui, c| {
        let g = ui.global::<CloudForm>();
        if !g.get_connected() && !g.get_busy() {
            refresh(&ui, c, |_| Ok(()));
        }
    });
    on!(on_reload, |ui, c| refresh(&ui, c, |_| Ok(())));
    on!(on_account_changed, |ui, c| refresh(&ui, c, |_| Ok(())));
    on!(on_save_token, |ui, c| {
        let g = ui.global::<CloudForm>();
        let token = g.get_token().to_string();
        g.set_token("".into()); // do not keep the token in the UI
        refresh(&ui, c, move |c| c.save_token(&token));
    });
    on!(on_forget_token, |ui, c| {
        ui.global::<CloudForm>().set_connected(false);
        ACCOUNT_IDS.with(|ids| ids.borrow_mut().clear());
        refresh(&ui, c, |c| c.disconnect());
    });
    let (c, w) = (cloud.clone(), ui.as_weak());
    g.on_connect_cli(move |name| {
        if let Some(ui) = w.upgrade() {
            use_tool(&ui, &c, &name, false);
        }
    });
    let (c, w) = (cloud.clone(), ui.as_weak());
    g.on_install_cli(move |name| {
        if let Some(ui) = w.upgrade() {
            use_tool(&ui, &c, &name, true);
        }
    });
    g.on_open_token_page(|| {
        let _ = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" }).arg("https://dash.cloudflare.com/profile/api-tokens").spawn();
    });
    let (c, w) = (cloud.clone(), ui.as_weak());
    g.on_open_zone(move |id, name| {
        let Some(ui) = w.upgrade() else { return };
        let g = ui.global::<CloudForm>();
        g.set_dns_title(name);
        g.set_dns_error("".into());
        g.set_dns_rows(rows(Vec::new()));
        g.set_dns_busy(true);
        let gen = DNS_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let (c, w, id) = (c.clone(), ui.as_weak(), id.to_string());
        std::thread::spawn(move || {
            let out = c.dns(&id);
            let _ = w.upgrade_in_event_loop(move |ui| {
                if DNS_GEN.load(Ordering::SeqCst) != gen {
                    return;
                }
                let g = ui.global::<CloudForm>();
                g.set_dns_busy(false);
                match out {
                    Ok(list) => g.set_dns_rows(rows(list)),
                    Err(e) => g.set_dns_error(e.into()),
                }
            });
        });
    });
}

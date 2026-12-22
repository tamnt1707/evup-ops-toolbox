//! Cloudflare page: connects `CloudForm` (Slint global) to `ops_app::cloud`. Network calls run on background threads.
use crate::{AppWindow, CloudBar, CloudChart, CloudForm, CloudLog, CloudMeter, CloudRow, CloudSection, CloudTile};
use ops_app::cloud::{Cloud, Connect, Page};
use ops_app::dashboard::{self, Shape};
use ops_app::records::{self, LogLine};
use ops_cloudflare::{Kind, LogQuery, Row, Span, Tool, MAX_LOG_EVENTS};
use ops_core::OnLine;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

/// Sequence number of the latest load; older results are dropped.
static LOAD_GEN: AtomicU64 = AtomicU64::new(0);
static DETAIL_GEN: AtomicU64 = AtomicU64::new(0);
static LOG_GEN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static ACCOUNT_IDS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static LOG_LINES: RefCell<Vec<LogLine>> = const { RefCell::new(Vec::new()) };
}

fn rows(v: Vec<Row>) -> ModelRc<CloudRow> {
    let v: Vec<CloudRow> = v.into_iter().map(|r| CloudRow { id: r.id.into(), title: r.title.into(), detail: r.detail.into() }).collect();
    ModelRc::new(VecModel::from(v))
}

fn meters(list: Vec<dashboard::Meter>) -> ModelRc<CloudMeter> {
    let list: Vec<CloudMeter> = list.into_iter().map(|m| CloudMeter { label: m.label.into(), value: m.value.into(), ratio: m.ratio, level: m.level }).collect();
    ModelRc::new(VecModel::from(list))
}

fn chart_model(c: dashboard::Chart) -> CloudChart {
    let bars: Vec<CloudBar> = c
        .bars
        .into_iter()
        .map(|b| CloudBar {
            label: b.label.into(),
            value: b.value.into(),
            ratio: b.ratio,
            peak: b.peak,
            slot: b.slot,
            share: b.share,
            start: b.start,
            path: b.path.into(),
        })
        .collect();
    CloudChart {
        title: c.title.into(),
        error: c.error.into(),
        bars: ModelRc::new(VecModel::from(bars)),
        shape: match c.shape {
            Shape::Columns => 0,
            Shape::Bars => 1,
            Shape::Area => 2,
            Shape::Donut => 3,
            Shape::Stack => 4,
        },
        bad: c.bad,
        line: c.line.into(),
        area: c.area.into(),
        total: c.total.into(),
    }
}

/// Empty every tab, so each is fetched again when opened.
fn reset(ui: &AppWindow) {
    ui.global::<CloudForm>().set_plan_title("".into());
    let g = ui.global::<CloudForm>();
    let sections: Vec<CloudSection> = Kind::ALL
        .iter()
        .map(|k| CloudSection {
            name: k.title().into(),
            title: k.title().into(),
            error: "".into(),
            zones: *k == Kind::Zones,
            rows: rows(Vec::new()),
            charts: ModelRc::new(VecModel::from(Vec::<CloudChart>::new())),
            loaded: false,
        })
        .collect();
    g.set_sections(ModelRc::new(VecModel::from(sections)));
    g.set_overview_loaded(false);
    g.set_log_loaded(false);
    g.set_log_error("".into());
    show_logs(&g, Vec::new());
}

fn span_of(g: &CloudForm) -> Span {
    Span::ALL.get(g.get_span_index().max(0) as usize).copied().unwrap_or_default()
}

fn pairs(list: Vec<(String, String)>) -> ModelRc<CloudRow> {
    let v: Vec<CloudRow> = list.into_iter().map(|(k, v)| CloudRow { id: "".into(), title: k.into(), detail: v.into() }).collect();
    ModelRc::new(VecModel::from(v))
}

fn charts_model(list: Vec<dashboard::Chart>) -> ModelRc<CloudChart> {
    ModelRc::new(VecModel::from(list.into_iter().map(chart_model).collect::<Vec<_>>()))
}

fn account_of(g: &CloudForm) -> String {
    ACCOUNT_IDS.with(|ids| ids.borrow().get(g.get_account_index().max(0) as usize).cloned()).unwrap_or_default()
}

fn show_logs(g: &CloudForm, lines: Vec<LogLine>) {
    let shown: Vec<CloudLog> = lines.iter().map(|l| CloudLog { title: l.title.as_str().into(), detail: l.detail.as_str().into(), bad: l.bad }).collect();
    g.set_log_lines(ModelRc::new(VecModel::from(shown)));
    LOG_LINES.with(|l| *l.borrow_mut() = lines);
}

/// Read the logs the filter asks for. The Worker names for the filter come along.
fn load_logs(ui: &AppWindow, cloud: &Cloud) {
    let g = ui.global::<CloudForm>();
    let account = account_of(&g);
    let chosen = usize::try_from(g.get_log_worker_index()).ok().filter(|i| *i > 0).and_then(|i| g.get_log_workers().row_data(i));
    let query = LogQuery {
        worker: chosen.map(|w| w.to_string()),
        hours: span_of(&g).hours(),
        errors_only: g.get_log_errors_only(),
        search: Some(g.get_log_search().to_string()).filter(|s| !s.is_empty()),
        limit: MAX_LOG_EVENTS,
    };
    g.set_log_busy(true);
    g.set_log_error("".into());
    let gen = LOG_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let (weak, cloud) = (ui.as_weak(), cloud.clone());
    std::thread::spawn(move || {
        let names = cloud.worker_names(&account);
        let events = cloud.logs(&account, &query);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if LOG_GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            let g = ui.global::<CloudForm>();
            g.set_log_busy(false);
            g.set_log_loaded(true);
            if let Ok(names) = names {
                let all: SharedString = ops_core::tr!("All Workers", "Tất cả Worker").into();
                let list: Vec<SharedString> = std::iter::once(all).chain(names.iter().map(|n| n.as_str().into())).collect();
                let index = query.worker.as_ref().and_then(|w| names.iter().position(|n| n == w)).map_or(0, |i| i + 1);
                g.set_log_workers(ModelRc::new(VecModel::from(list)));
                g.set_log_worker_index(index as i32);
            }
            match events {
                Ok(events) => show_logs(&g, records::log_lines(&events)),
                Err(e) => {
                    show_logs(&g, Vec::new());
                    g.set_log_error(e.into());
                }
            }
        });
    });
}

/// Empty the panel about one resource and give it a title.
fn clear_detail(g: &CloudForm, title: SharedString) {
    DETAIL_GEN.fetch_add(1, Ordering::SeqCst);
    g.set_detail_title(title);
    g.set_detail_busy(false);
    g.set_detail_error("".into());
    g.set_detail_worker("".into());
    g.set_detail_fields(rows(Vec::new()));
    g.set_detail_records(rows(Vec::new()));
    g.set_detail_links(rows(Vec::new()));
    g.set_detail_extra(rows(Vec::new()));
    g.set_detail_queries(meters(Vec::new()));
    g.set_detail_charts(charts_model(Vec::new()));
}

fn show(ui: &AppWindow, page: Option<Page>) {
    let g = ui.global::<CloudForm>();
    let Some(page) = page else {
        g.set_connected(false);
        return;
    };
    let names: Vec<SharedString> = page.accounts.iter().map(|a| a.name.as_str().into()).collect();
    let index = page.accounts.iter().position(|a| a.id == page.account_id).unwrap_or(0);
    ACCOUNT_IDS.with(|ids| *ids.borrow_mut() = page.accounts.iter().map(|a| a.id.clone()).collect());
    g.set_accounts(ModelRc::new(VecModel::from(names)));
    g.set_account_index(index as i32);
    g.set_auth(page.auth.name().into());
    if page.auth.name() == "wrangler" && g.get_tab() < 0 {
        g.set_tab(0);
    }
    let span = span_of(&g);
    let charts = dashboard::charts(&page.stats, span);
    match page.section {
        None => {
            let plan = page.plan.as_ref().map(dashboard::plan_view).unwrap_or_default();
            g.set_plan_title(plan.title.into());
            g.set_plan_period(plan.period.into());
            g.set_plan_other(plan.other.into());
            g.set_plan_error(plan.error.into());
            g.set_plan_meters(meters(plan.meters));
            let tiles: Vec<CloudTile> = dashboard::tiles(&page.stats, span)
                .into_iter()
                .map(|t| CloudTile { label: t.label.into(), value: t.value.into(), note: t.note.into() })
                .collect();
            g.set_tiles(ModelRc::new(VecModel::from(tiles)));
            g.set_charts(ModelRc::new(VecModel::from(charts.into_iter().map(chart_model).collect::<Vec<_>>())));
            g.set_overview_loaded(true);
        }
        Some(s) => {
            let compared = dashboard::tab_charts(s.kind, s.rows.as_deref().unwrap_or(&[]), &page.rankings, span);
            let listed = s.rows.as_deref().unwrap_or(&[]);
            let mut codes = page.status.as_ref().map(|d| dashboard::status_charts(d, listed, None, span)).unwrap_or_default();
            codes.extend(page.security.as_ref().map(|d| dashboard::security_charts(d, listed, None, span)).unwrap_or_default());
            let own: Vec<CloudChart> = charts.into_iter().filter(|c| c.service == s.kind).chain(codes).chain(compared).map(chart_model).collect();
            let (title, error, list) = match s.rows {
                Ok(list) => (format!("{}  ·  {}", s.kind.title(), list.len()), String::new(), list),
                Err(e) => (s.kind.title().to_string(), e, Vec::new()),
            };
            if let Some(i) = Kind::ALL.iter().position(|k| *k == s.kind) {
                g.get_sections().set_row_data(
                    i,
                    CloudSection {
                        name: s.kind.title().into(),
                        title: title.into(),
                        error: error.into(),
                        zones: s.kind == Kind::Zones,
                        rows: rows(list),
                        charts: ModelRc::new(VecModel::from(own)),
                        loaded: true,
                    },
                );
            }
        }
    }
    g.set_connected(true);
}

/// Run `job` and then load the open tab for the selected account.
fn refresh(ui: &AppWindow, cloud: &Cloud, job: impl FnOnce(&Cloud) -> Result<(), String> + Send + 'static) {
    let g = ui.global::<CloudForm>();
    g.set_busy(true);
    g.set_error("".into());
    let account = account_of(&g);
    let tab = usize::try_from(g.get_tab() - 1).ok().and_then(|i| Kind::ALL.get(i).copied());
    let span = span_of(&g);
    g.set_period(dashboard::period(span).into());
    let gen = LOAD_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let (weak, cloud) = (ui.as_weak(), cloud.clone());
    std::thread::spawn(move || {
        let out = job(&cloud).and_then(|()| cloud.load(&account, tab, span));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if LOAD_GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            let g = ui.global::<CloudForm>();
            g.set_busy(false);
            match out {
                Ok(page) => show(&ui, page),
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
    reset(ui);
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
            reset(&ui);
            refresh(&ui, c, |_| Ok(()));
        }
    });
    on!(on_open_tab, |ui, c| {
        let g = ui.global::<CloudForm>();
        if g.get_tab() < 0 {
            if !g.get_log_loaded() && !g.get_log_busy() {
                load_logs(&ui, c);
            }
            return;
        }
        let loaded = match usize::try_from(g.get_tab() - 1) {
            Ok(i) => g.get_sections().row_data(i).is_some_and(|s| s.loaded),
            Err(_) => g.get_overview_loaded(),
        };
        if !loaded {
            refresh(&ui, c, |_| Ok(()));
        }
    });
    on!(on_reload, |ui, c| {
        c.forget();
        reset(&ui);
        refresh(&ui, c, |_| Ok(()));
        if ui.global::<CloudForm>().get_tab() < 0 {
            load_logs(&ui, c);
        }
    });
    on!(on_account_changed, |ui, c| {
        let g = ui.global::<CloudForm>();
        g.set_log_worker_index(0);
        g.set_log_workers(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
        reset(&ui);
        refresh(&ui, c, |_| Ok(()));
        if ui.global::<CloudForm>().get_tab() < 0 {
            load_logs(&ui, c);
        }
    });
    // Another period: every tab is drawn again, from the cache where it was seen before.
    on!(on_span_changed, |ui, c| {
        reset(&ui);
        refresh(&ui, c, |_| Ok(()));
        if ui.global::<CloudForm>().get_tab() < 0 {
            load_logs(&ui, c);
        }
    });
    on!(on_load_logs, |ui, c| load_logs(&ui, c));
    on!(on_save_token, |ui, c| {
        let g = ui.global::<CloudForm>();
        let token = g.get_token().to_string();
        g.set_token("".into()); // do not keep the token in the UI
        reset(&ui);
        refresh(&ui, c, move |c| c.save_token(&token));
    });
    on!(on_forget_token, |ui, c| {
        ui.global::<CloudForm>().set_connected(false);
        ACCOUNT_IDS.with(|ids| ids.borrow_mut().clear());
        reset(&ui);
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
    g.on_open_item(move |id, title| {
        let Some(ui) = w.upgrade() else { return };
        let g = ui.global::<CloudForm>();
        let Some(kind) = usize::try_from(g.get_tab() - 1).ok().and_then(|i| Kind::ALL.get(i).copied()) else { return };
        clear_detail(&g, title.clone());
        let workers = kind == Kind::Workers;
        g.set_detail_worker(if workers { title } else { "".into() });
        g.set_detail_links_title(if workers { ops_core::tr!("Connected to", "Kết nối tới") } else { ops_core::tr!("Used by Workers", "Worker đang dùng") }.into());
        g.set_detail_extra_title(if workers { ops_core::tr!("Latest deployments", "Các lần deploy gần đây") } else { ops_core::tr!("Certificates", "Chứng chỉ") }.into());
        let span = span_of(&g);
        g.set_detail_busy(true);
        let gen = DETAIL_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let (c, w, id) = (c.clone(), ui.as_weak(), id.to_string());
        std::thread::spawn(move || {
            let out = c.detail(kind, &id, span);
            let _ = w.upgrade_in_event_loop(move |ui| {
                if DETAIL_GEN.load(Ordering::SeqCst) != gen {
                    return;
                }
                let g = ui.global::<CloudForm>();
                g.set_detail_busy(false);
                match out {
                    Ok(d) => {
                        g.set_detail_fields(pairs(d.fields));
                        g.set_detail_charts(charts_model(d.charts));
                        g.set_detail_records(rows(d.records));
                        g.set_detail_links(pairs(d.links));
                        let extra = if d.certificates.is_empty() { records::deployment_lines(&d.deployments) } else { records::certificate_lines(&d.certificates) };
                        g.set_detail_extra(pairs(extra));
                        g.set_detail_queries(meters(d.queries));
                        g.set_detail_error(d.errors.join("\n").into());
                    }
                    Err(e) => g.set_detail_error(e.into()),
                }
            });
        });
    });
    let w = ui.as_weak();
    g.on_open_log(move |index| {
        let Some(ui) = w.upgrade() else { return };
        let line = usize::try_from(index).ok().and_then(|i| LOG_LINES.with(|l| l.borrow().get(i).cloned()));
        let Some(line) = line else { return };
        let g = ui.global::<CloudForm>();
        clear_detail(&g, line.title.into());
        g.set_detail_fields(pairs(line.fields));
    });
    let (c, w) = (cloud.clone(), ui.as_weak());
    g.on_view_logs(move |worker| {
        let Some(ui) = w.upgrade() else { return };
        let g = ui.global::<CloudForm>();
        g.set_detail_title("".into());
        g.set_tab(-1);
        // The filter may not know the names yet, so it starts as this one alone.
        let all: SharedString = ops_core::tr!("All Workers", "Tất cả Worker").into();
        g.set_log_workers(ModelRc::new(VecModel::from(vec![all, worker])));
        g.set_log_worker_index(1);
        g.set_log_errors_only(false);
        g.set_log_search("".into());
        load_logs(&ui, &c);
    });
}

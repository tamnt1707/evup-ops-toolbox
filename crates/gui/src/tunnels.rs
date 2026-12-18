//! Tunnel screen: connects `TunnelForm` (Slint global) to the Controller and the scan functions.
use ops_core::tr;
use crate::{short_name, AppWindow, TunnelForm, TunnelRow};
use ops_app::{discover, AppState, Controller};
use ops_tunnel::{Kind, Target, TunnelSpec, TunnelStatus};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

/// One choice in a scanned select list.
#[derive(Clone)]
struct Choice {
    value: String,
    name: String,
    port: Option<u16>,
}

thread_local! {
    /// Last name filled in by the app; overwrite the name only when it is empty or still that value.
    static AUTO_NAME: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn autofill_name(g: &TunnelForm<'_>, name: &str) {
    let cur = g.get_name().to_string();
    AUTO_NAME.with(|a| {
        let mut a = a.borrow_mut();
        if cur.trim().is_empty() || cur == *a {
            g.set_name(name.into());
            *a = name.to_string();
        }
    });
}


fn summary(t: &TunnelSpec) -> String {
    match &t.target {
        Target::Kube { context, namespace, kind, resource } => {
            let ctx = context.as_deref().map(short_name).unwrap_or_else(|| tr!("default context", "context mặc định"));
            format!("{ctx}  ·  {namespace}  ·  {}/{resource}", kind.as_str())
        }
        Target::Ssm { profile, region, instance_id, instance_name, host } => {
            let inst = if instance_name.is_empty() { instance_id.clone() } else { format!("{instance_name} ({instance_id})") };
            format!("SSM  ·  {profile}  ·  {region}  ·  {inst} → {host}")
        }
    }
}

pub fn push(ui: &AppWindow, s: &AppState) {
    let g = ui.global::<TunnelForm>();
    let row = |(t, st): &(TunnelSpec, TunnelStatus)| {
            let (code, detail) = match st {
                TunnelStatus::Stopped => (0, String::new()),
                TunnelStatus::Running => (1, String::new()),
                TunnelStatus::Failed(e) => (2, e.chars().take(140).collect()),
                TunnelStatus::Starting => (3, String::new()),
            };
            let dest = match &t.target {
                Target::Ssm { .. } => format!("127.0.0.1:{} → RDS:{}", t.local_port, t.remote_port),
                Target::Kube { .. } => format!("127.0.0.1:{} → {}", t.local_port, t.remote_port),
            };
            TunnelRow {
                id: t.id.clone().into(),
                name: t.name.clone().into(),
                summary: summary(t).into(),
                ports: dest.into(),
                status: code,
                detail: detail.into(),
            }
    };
    let rows = |ssm: bool| {
        let v: Vec<TunnelRow> = s.tunnels.iter().filter(|(t, _)| matches!(t.target, Target::Ssm { .. }) == ssm).map(row).collect();
        ModelRc::new(VecModel::from(v))
    };
    let mut ctx_opts: Vec<SharedString> = vec![tr!("Current default context", "Context mặc định hiện tại").into()];
    ctx_opts.extend(s.contexts.iter().map(|c| SharedString::from(short_name(&c.name))));
    let profiles: Vec<SharedString> = s.profiles.iter().map(|(p, _)| SharedString::from(p.name.as_str())).collect();
    g.set_kube_tunnels(rows(false));
    g.set_ssm_tunnels(rows(true));
    g.set_context_options(ModelRc::new(VecModel::from(ctx_opts)));
    g.set_profile_options(ModelRc::new(VecModel::from(profiles)));
}

fn profile_region(s: &AppState, name: &str) -> String {
    s.profiles.iter().find(|(p, _)| p.name == name).and_then(|(p, _)| p.region.clone()).unwrap_or_default()
}

/// Profile and region selected in the form (an empty region falls back to the profile's).
fn form_profile_region(ui: &AppWindow, ctl: &Controller) -> Result<(String, String), String> {
    let g = ui.global::<TunnelForm>();
    let s = ctl.snapshot();
    let profile = s
        .profiles
        .get(g.get_profile_index().max(0) as usize)
        .map(|(p, _)| p.name.clone())
        .ok_or_else(|| tr!("There is no AWS profile to choose", "Chưa có AWS profile nào để chọn"))?;
    let mut region = g.get_region().trim().to_string();
    if region.is_empty() {
        region = profile_region(&s, &profile);
    }
    if region.is_empty() {
        return Err(tr!("Enter a region (e.g. ap-northeast-1)", "Hãy nhập region (vd ap-northeast-1)"));
    }
    Ok((profile, region))
}

fn form_context(ui: &AppWindow, ctl: &Controller) -> Option<String> {
    let idx = ui.global::<TunnelForm>().get_ctx_index();
    if idx <= 0 {
        return None;
    }
    ctl.snapshot().contexts.get(idx as usize - 1).map(|c| c.name.clone())
}

const NS: usize = 0;
const RES: usize = 1;
const INST: usize = 2;
const DB: usize = 3;
fn placeholder(k: usize) -> String {
    match k {
        NS => tr!("— Choose a namespace —", "— Chọn namespace —"),
        RES => tr!("— Choose a service / pod —", "— Chọn service / pod —"),
        INST => tr!("— Choose a bastion —", "— Chọn bastion —"),
        _ => tr!("— Choose a database —", "— Chọn database —"),
    }
}

#[derive(Default)]
struct Lists {
    items: [Vec<Choice>; 4],
    gen: [u64; 4],
}

thread_local! {
    /// "profile/region" of the latest EC2 scan, to ignore region-field blur events that change nothing.
    static LAST_SCOPE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static LISTS: std::cell::RefCell<Lists> = std::cell::RefCell::new(Lists::default());
}

fn ports_text(ports: &[u16]) -> String {
    if ports.is_empty() {
        tr!("no declared port", "không khai báo port")
    } else {
        format!("port {}", ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", "))
    }
}

fn kind_of(g: &TunnelForm<'_>) -> Kind {
    if g.get_kind_index() == 1 { Kind::Pod } else { Kind::Svc }
}

/// Current value of one list in the form ("" = not selected).
fn current(g: &TunnelForm<'_>, k: usize) -> String {
    match k {
        NS => g.get_ns(),
        RES => g.get_resource(),
        INST => g.get_instance(),
        _ => g.get_host(),
    }
    .to_string()
}

fn set_current(g: &TunnelForm<'_>, k: usize, v: &str) {
    match k {
        NS => g.set_ns(v.into()),
        RES => g.set_resource(v.into()),
        INST => g.set_instance(v.into()),
        _ => g.set_host(v.into()),
    }
}

/// Set model, selected index and note of list k. Item 0 is always the "choose ..." placeholder.
fn show(g: &TunnelForm<'_>, k: usize, labels: &[String], index: i32, note: &str) {
    let mut v: Vec<SharedString> = vec![placeholder(k).into()];
    v.extend(labels.iter().map(|l| SharedString::from(l.as_str())));
    let model = ModelRc::new(VecModel::from(v));
    let note = SharedString::from(note);
    match k {
        NS => { g.set_ns_options(model); g.set_ns_index(index); g.set_ns_note(note); }
        RES => { g.set_res_options(model); g.set_res_index(index); g.set_res_note(note); }
        INST => { g.set_inst_options(model); g.set_inst_index(index); g.set_inst_note(note); }
        _ => { g.set_db_options(model); g.set_db_index(index); g.set_db_note(note); }
    }
}

fn clear_list(ui: &AppWindow, k: usize, note: &str) {
    LISTS.with(|l| {
        let mut l = l.borrow_mut();
        l.gen[k] += 1;
        l.items[k].clear();
    });
    show(&ui.global::<TunnelForm>(), k, &[], 0, note);
}

type ScanOut = Result<Vec<(Choice, String)>, String>;

/// Scan (read-only) on a background thread and fill the select. Results older than the latest scan are dropped.
fn load(ui: &AppWindow, ctl: &Controller, k: usize) {
    let g = ui.global::<TunnelForm>();
    let job: Box<dyn FnOnce() -> ScanOut + Send> = match k {
        NS => {
            let ctx = form_context(ui, ctl);
            Box::new(move || {
                Ok(discover::namespaces(ctx.as_deref())?
                    .into_iter()
                    .map(|n| (Choice { value: n.clone(), name: n.clone(), port: None }, n))
                    .collect())
            })
        }
        RES => {
            let ns = current(&g, NS);
            if ns.is_empty() {
                clear_list(ui, RES, &tr!("Choose a namespace first", "Hãy chọn namespace trước"));
                return;
            }
            let (ctx, kind) = (form_context(ui, ctl), kind_of(&g));
            Box::new(move || {
                Ok(discover::resources(ctx.as_deref(), &ns, kind)?
                    .into_iter()
                    .map(|r| {
                        let label = format!("{}  ·  {}", r.name, ports_text(&r.ports));
                        (Choice { value: r.name.clone(), name: r.name, port: r.ports.first().copied() }, label)
                    })
                    .collect())
            })
        }
        INST | DB => {
            let (profile, region) = match form_profile_region(ui, ctl) {
                Ok(v) => v,
                Err(e) => {
                    clear_list(ui, k, &e);
                    return;
                }
            };
            if k == INST {
                LAST_SCOPE.with(|l| *l.borrow_mut() = format!("{profile}/{region}"));
                Box::new(move || {
                    Ok(discover::instances(&profile, &region, "")?
                        .into_iter()
                        .map(|i| {
                            let name = if i.name.is_empty() { i.id.clone() } else { i.name.clone() };
                            let label = format!("{name}  ·  {}  ·  {}", i.id, i.private_ip);
                            (Choice { value: i.id, name, port: None }, label)
                        })
                        .collect())
                })
            } else {
                Box::new(move || {
                    Ok(discover::databases(&profile, &region)?
                        .into_iter()
                        .map(|d| {
                            let label = format!("{}  ·  {}:{}", d.id, d.host, d.port);
                            (Choice { value: d.host, name: d.id, port: Some(d.port) }, label)
                        })
                        .collect())
                })
            }
        }
        _ => return,
    };
    let gen = LISTS.with(|l| {
        let mut l = l.borrow_mut();
        l.gen[k] += 1;
        l.gen[k]
    });
    show(&g, k, &[], 0, &tr!("Scanning…", "Đang quét…"));
    let (weak, ctl) = (ui.as_weak(), ctl.clone());
    std::thread::spawn(move || {
        let out = job();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if LISTS.with(|l| l.borrow().gen[k]) != gen {
                return;
            }
            match out {
                Ok(v) => fill(&ui, &ctl, k, v),
                Err(e) => {
                    let g = ui.global::<TunnelForm>();
                    // Keep the saved value (when editing a tunnel) so it stays visible and can still be saved.
                    let cur = current(&g, k);
                    let kept: Vec<(Choice, String)> = if cur.is_empty() {
                        vec![]
                    } else {
                        vec![(Choice { value: cur.clone(), name: cur.clone(), port: None }, cur)]
                    };
                    let labels: Vec<String> = kept.iter().map(|(_, l)| l.clone()).collect();
                    LISTS.with(|l| l.borrow_mut().items[k] = kept.into_iter().map(|(c, _)| c).collect());
                    show(&g, k, &labels, if labels.is_empty() { 0 } else { 1 }, &e);
                }
            }
        });
    });
}

/// Fill the select; keep the old choice if present, prefer "default" for namespaces, otherwise require a pick.
fn fill(ui: &AppWindow, ctl: &Controller, k: usize, found: Vec<(Choice, String)>) {
    let g = ui.global::<TunnelForm>();
    let want = current(&g, k);
    let mut choices: Vec<Choice> = found.iter().map(|(c, _)| c.clone()).collect();
    let mut labels: Vec<String> = found.into_iter().map(|(_, l)| l).collect();
    let mut idx = choices.iter().position(|c| !want.is_empty() && c.value == want);
    if idx.is_none() && !want.is_empty() {
        // The saved value is no longer in the scan: still show it so the user can see and change it.
        choices.insert(0, Choice { value: want.clone(), name: want.clone(), port: None });
        labels.insert(0, tr!("{want}  (not in the scan results)", "{want}  (không còn trong kết quả quét)"));
        idx = Some(0);
    }
    if idx.is_none() && k == NS {
        idx = choices.iter().position(|c| c.value == "default");
    }
    let note = if choices.is_empty() { tr!("Nothing found", "Không tìm thấy gì") } else { String::new() };
    show(&g, k, &labels, idx.map_or(0, |i| i as i32 + 1), &note);
    LISTS.with(|l| l.borrow_mut().items[k] = choices);
    match idx {
        Some(i) => apply(ui, ctl, k, i, false),
        None => set_current(&g, k, ""),
    }
    if k == NS {
        load(ui, ctl, RES);
    }
}

/// Apply the i-th choice (not counting the placeholder) of list k to the form.
fn apply(ui: &AppWindow, ctl: &Controller, k: usize, i: usize, user: bool) {
    let g = ui.global::<TunnelForm>();
    let Some(c) = LISTS.with(|l| l.borrow().items[k].get(i).cloned()) else { return };
    let before = current(&g, k);
    set_current(&g, k, &c.value);
    match k {
        NS if user && before != c.value => {
            set_current(&g, RES, "");
            load(ui, ctl, RES);
        }
        RES => {
            autofill_name(&g, &c.name);
            fill_ports(&g, c.port, false);
        }
        INST => g.set_instance_name(c.name.into()),
        DB => {
            autofill_name(&g, &c.name);
            fill_ports(&g, c.port, user);
        }
        _ => {}
    }
}

fn fill_ports(g: &TunnelForm<'_>, port: Option<u16>, remote_always: bool) {
    let Some(port) = port else { return };
    if remote_always || g.get_remote().trim().is_empty() {
        g.set_remote(port.to_string().into());
    }
    if g.get_local().trim().is_empty() {
        // Ports < 1024 need root: suggest a higher one.
        g.set_local((if port >= 1024 { port } else { port + 10000 }).to_string().into());
    }
}

/// The user picked item `index` (0 = the placeholder, i.e. clear the choice).
fn choose(ui: &AppWindow, ctl: &Controller, k: usize, index: i32) {
    let g = ui.global::<TunnelForm>();
    if index <= 0 {
        set_current(&g, k, "");
        if k == INST {
            g.set_instance_name("".into());
        }
        if k == NS {
            set_current(&g, RES, "");
            load(ui, ctl, RES);
        }
        return;
    }
    apply(ui, ctl, k, index as usize - 1, true);
}

fn load_for_type(ui: &AppWindow, ctl: &Controller) {
    if ui.global::<TunnelForm>().get_type_index() == 1 {
        load(ui, ctl, INST);
        load(ui, ctl, DB);
    } else {
        load(ui, ctl, NS);
    }
}

fn reset_form(ui: &AppWindow, ctl: &Controller, type_index: i32) {
    let g = ui.global::<TunnelForm>();
    let s = ctl.snapshot();
    let sel = s.selected.as_deref().and_then(|n| s.profiles.iter().position(|(p, _)| p.name == n)).unwrap_or(0);
    AUTO_NAME.with(|a| a.borrow_mut().clear());
    g.set_id("".into());
    g.set_name("".into());
    g.set_type_index(type_index);
    g.set_ctx_index(0);
    g.set_ns("default".into());
    g.set_kind_index(0);
    g.set_resource("".into());
    g.set_profile_index(sel as i32);
    g.set_region(s.profiles.get(sel).map(|(p, _)| p.region.clone().unwrap_or_default()).unwrap_or_default().into());
    g.set_instance("".into());
    g.set_instance_name("".into());
    g.set_host("".into());
    g.set_local("".into());
    g.set_remote("".into());
    g.set_error("".into());
    g.set_open(true);
}

fn open_new(ui: &AppWindow, ctl: &Controller, type_index: i32) {
    reset_form(ui, ctl, type_index);
    load_for_type(ui, ctl);
}

fn open_edit(ui: &AppWindow, ctl: &Controller, id: &str) {
    let g = ui.global::<TunnelForm>();
    let s = ctl.snapshot();
    let Some((t, _)) = s.tunnels.iter().find(|(t, _)| t.id == id) else { return };
    reset_form(ui, ctl, i32::from(matches!(t.target, Target::Ssm { .. })));
    g.set_id(t.id.clone().into());
    g.set_name(t.name.clone().into());
    g.set_local(t.local_port.to_string().into());
    g.set_remote(t.remote_port.to_string().into());
    match &t.target {
        Target::Kube { context, namespace, kind, resource } => {
            g.set_type_index(0);
            let idx = context.as_ref().and_then(|n| s.contexts.iter().position(|c| &c.name == n)).map(|i| i as i32 + 1).unwrap_or(0);
            g.set_ctx_index(idx);
            g.set_ns(namespace.clone().into());
            g.set_kind_index(if *kind == Kind::Pod { 1 } else { 0 });
            g.set_resource(resource.clone().into());
        }
        Target::Ssm { profile, region, instance_id, instance_name, host } => {
            g.set_type_index(1);
            match s.profiles.iter().position(|(p, _)| &p.name == profile) {
                Some(i) => g.set_profile_index(i as i32),
                None => g.set_error(tr!("Profile \"{profile}\" is no longer in ~/.aws, choose again", "Profile \"{profile}\" không còn trong ~/.aws, hãy chọn lại").into()),
            }
            g.set_region(region.clone().into());
            g.set_instance(instance_id.clone().into());
            g.set_instance_name(instance_name.clone().into());
            g.set_host(host.clone().into());
        }
    }
    load_for_type(ui, ctl);
}

fn save(ui: &AppWindow, ctl: &Controller) {
    let g = ui.global::<TunnelForm>();
    // If only one port is typed, use it for both (the common case: local = remote).
    let (mut local, mut remote) = (g.get_local().to_string(), g.get_remote().to_string());
    match (local.trim().is_empty(), remote.trim().is_empty()) {
        (true, false) => local = remote.clone(),
        (false, true) => remote = local.clone(),
        _ => {}
    }
    let result = (|| {
        let local_port = ops_tunnel::parse_port(&local, &tr!("Local port", "Cổng local"))?;
        let remote_port = ops_tunnel::parse_port(&remote, &tr!("Remote port", "Cổng đích"))?;
        let target = if g.get_type_index() == 1 {
            let (profile, region) = form_profile_region(ui, ctl)?;
            if g.get_instance().trim().is_empty() {
                return Err(tr!("Choose a bastion (EC2)", "Hãy chọn bastion (EC2)"));
            }
            if g.get_host().trim().is_empty() {
                return Err(tr!("Choose the target database (RDS)", "Hãy chọn database đích (RDS)"));
            }
            Target::Ssm {
                profile,
                region,
                instance_id: g.get_instance().trim().to_string(),
                instance_name: g.get_instance_name().trim().to_string(),
                host: g.get_host().trim().to_string(),
            }
        } else {
            if g.get_ns().trim().is_empty() {
                return Err(tr!("Choose a namespace", "Hãy chọn namespace"));
            }
            if g.get_resource().trim().is_empty() {
                return Err(tr!("Choose a service or pod", "Hãy chọn service hoặc pod"));
            }
            Target::Kube {
                context: form_context(ui, ctl),
                namespace: g.get_ns().trim().to_string(),
                kind: if g.get_kind_index() == 1 { Kind::Pod } else { Kind::Svc },
                resource: g.get_resource().trim().to_string(),
            }
        };
        ctl.save_tunnel(TunnelSpec {
            id: g.get_id().to_string(),
            name: g.get_name().trim().to_string(),
            target,
            local_port,
            remote_port,
        })
    })();
    match result {
        Ok(()) => {
            g.set_error("".into());
            g.set_open(false);
        }
        Err(e) => g.set_error(e.into()),
    }
}

pub fn wire(ui: &AppWindow, ctl: &Controller) {
    let g = ui.global::<TunnelForm>();
    {
        let (c, w) = (ctl.clone(), ui.as_weak());
        g.on_new_tunnel(move |type_index| {
            if let Some(ui) = w.upgrade() {
                open_new(&ui, &c, type_index);
            }
        });
    }
    {
        let (c, w) = (ctl.clone(), ui.as_weak());
        g.on_edit_tunnel(move |id| {
            if let Some(ui) = w.upgrade() {
                open_edit(&ui, &c, &id);
            }
        });
    }
    {
        let (c, w) = (ctl.clone(), ui.as_weak());
        g.on_save(move || {
            if let Some(ui) = w.upgrade() {
                save(&ui, &c);
            }
        });
    }
    macro_rules! on {
        ($setter:ident, |$ui:ident, $c:ident $(, $arg:ident)*| $body:expr) => {{
            let (c, w) = (ctl.clone(), ui.as_weak());
            g.$setter(move |$($arg),*| {
                if let Some($ui) = w.upgrade() {
                    let $c = &c;
                    $body;
                }
            });
        }};
    }
    fn kind_from(name: &str) -> usize {
        match name {
            "ns" => NS,
            "res" => RES,
            "inst" => INST,
            _ => DB,
        }
    }
    on!(on_choose, |ui, c, what, i| choose(&ui, c, kind_from(&what), i));
    on!(on_rescan, |ui, c, what| load(&ui, c, kind_from(&what)));
    on!(on_context_changed, |ui, c| load(&ui, c, NS));
    on!(on_kind_changed, |ui, c| {
        set_current(&ui.global::<TunnelForm>(), RES, "");
        load(&ui, c, RES);
    });
    on!(on_profile_changed, |ui, c| {
        let g = ui.global::<TunnelForm>();
        let s = c.snapshot();
        let name = s.profiles.get(g.get_profile_index().max(0) as usize).map(|(p, _)| p.name.clone()).unwrap_or_default();
        g.set_region(profile_region(&s, &name).into());
        set_current(&g, INST, "");
        set_current(&g, DB, "");
        g.set_instance_name("".into());
        load(&ui, c, INST);
        load(&ui, c, DB);
    });
    on!(on_region_changed, |ui, c| {
        let g = ui.global::<TunnelForm>();
        let Ok((profile, region)) = form_profile_region(&ui, c) else { return };
        if LAST_SCOPE.with(|l| *l.borrow() == format!("{profile}/{region}")) {
            return;
        }
        set_current(&g, INST, "");
        set_current(&g, DB, "");
        g.set_instance_name("".into());
        load(&ui, c, INST);
        load(&ui, c, DB);
    });
    let c = ctl.clone();
    g.on_start(move |id| c.start_tunnel(&id));
    let c = ctl.clone();
    g.on_stop(move |id| c.stop_tunnel(&id));
    let c = ctl.clone();
    g.on_remove(move |id| c.delete_tunnel(&id));
}

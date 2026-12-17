//! Màn Tunnel: nối `TunnelForm` (Slint global) với Controller và các hàm quét.
use crate::{short_name, AppWindow, PickerItem, TunnelForm, TunnelRow};
use ops_app::{discover, AppState, Controller};
use ops_tunnel::{Kind, Target, TunnelSpec, TunnelStatus};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::sync::{Arc, Mutex};

/// Một lựa chọn trong hộp chọn kết quả quét.
#[derive(Clone)]
struct Choice {
    value: String,
    name: String,
    port: Option<u16>,
}

thread_local! {
    /// Tên do app tự điền lần cuối; chỉ ghi đè tên khi nó còn trống hoặc vẫn là tên tự điền đó.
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

type Pending = Arc<Mutex<(String, Vec<Choice>)>>;

fn summary(t: &TunnelSpec) -> String {
    match &t.target {
        Target::Kube { context, namespace, kind, resource } => {
            let ctx = context.as_deref().map(short_name).unwrap_or_else(|| "context mặc định".into());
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
    let rows: Vec<TunnelRow> = s
        .tunnels
        .iter()
        .map(|(t, st)| {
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
        })
        .collect();
    let mut ctx_opts: Vec<SharedString> = vec!["Context mặc định hiện tại".into()];
    ctx_opts.extend(s.contexts.iter().map(|c| SharedString::from(short_name(&c.name))));
    let profiles: Vec<SharedString> = s.profiles.iter().map(|(p, _)| SharedString::from(p.name.as_str())).collect();
    g.set_tunnels(ModelRc::new(VecModel::from(rows)));
    g.set_context_options(ModelRc::new(VecModel::from(ctx_opts)));
    g.set_profile_options(ModelRc::new(VecModel::from(profiles)));
}

fn profile_region(s: &AppState, name: &str) -> String {
    s.profiles.iter().find(|(p, _)| p.name == name).and_then(|(p, _)| p.region.clone()).unwrap_or_default()
}

fn set_picker(ui: &AppWindow, title: &str, busy: bool, error: &str, items: Vec<(String, String)>) {
    let g = ui.global::<TunnelForm>();
    g.set_picker_title(title.into());
    g.set_picker_busy(busy);
    g.set_picker_error(error.into());
    let rows: Vec<PickerItem> = items.into_iter().map(|(l, d)| PickerItem { label: l.into(), detail: d.into() }).collect();
    g.set_picker_items(ModelRc::new(VecModel::from(rows)));
    g.set_picker_open(true);
}

/// Tên profile và region đang chọn trong form (region rỗng thì lấy của profile).
fn form_profile_region(ui: &AppWindow, ctl: &Controller) -> Result<(String, String), String> {
    let g = ui.global::<TunnelForm>();
    let s = ctl.snapshot();
    let profile = s
        .profiles
        .get(g.get_profile_index().max(0) as usize)
        .map(|(p, _)| p.name.clone())
        .ok_or("Chưa có AWS profile nào để chọn")?;
    let mut region = g.get_region().trim().to_string();
    if region.is_empty() {
        region = profile_region(&s, &profile);
    }
    if region.is_empty() {
        return Err("Hãy nhập region (vd ap-northeast-1)".into());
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

type ScanOut = Result<(String, Vec<Choice>, Vec<(String, String)>), String>;

fn ports_text(ports: &[u16]) -> String {
    if ports.is_empty() {
        "không khai báo port".into()
    } else {
        format!("port {}", ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", "))
    }
}

fn scan(ui: &AppWindow, ctl: &Controller, pending: &Pending, what: &str) {
    let g = ui.global::<TunnelForm>();
    let (title, job): (&str, Box<dyn FnOnce() -> ScanOut + Send>) = match what {
        "ns" => {
            let ctx = form_context(ui, ctl);
            (
                "Chọn namespace",
                Box::new(move || {
                    let v = discover::namespaces(ctx.as_deref())?;
                    let choices = v.iter().map(|n| Choice { value: n.clone(), name: n.clone(), port: None }).collect();
                    let items = v.into_iter().map(|n| (n, String::new())).collect();
                    Ok(("ns".into(), choices, items))
                }),
            )
        }
        "res" => {
            let ctx = form_context(ui, ctl);
            let ns = g.get_ns().trim().to_string();
            let kind = if g.get_kind_index() == 1 { Kind::Pod } else { Kind::Svc };
            if ns.is_empty() {
                set_picker(ui, "Chọn service / pod", false, "Hãy nhập hoặc quét namespace trước.", vec![]);
                return;
            }
            (
                if kind == Kind::Pod { "Chọn pod (đang chạy)" } else { "Chọn service" },
                Box::new(move || {
                    let v = discover::resources(ctx.as_deref(), &ns, kind)?;
                    let choices = v.iter().map(|r| Choice { value: r.name.clone(), name: r.name.clone(), port: r.ports.first().copied() }).collect();
                    let items = v.iter().map(|r| (r.name.clone(), ports_text(&r.ports))).collect();
                    Ok(("res".into(), choices, items))
                }),
            )
        }
        "inst" | "rds" => {
            let (profile, region) = match form_profile_region(ui, ctl) {
                Ok(v) => v,
                Err(e) => {
                    set_picker(ui, if what == "inst" { "Chọn bastion" } else { "Chọn database" }, false, &e, vec![]);
                    return;
                }
            };
            if what == "inst" {
                let filter = g.get_filter().to_string();
                (
                    "Chọn bastion (EC2 đang chạy)",
                    Box::new(move || {
                        let v = discover::instances(&profile, &region, &filter)?;
                        let choices = v.iter().map(|i| Choice { value: i.id.clone(), name: i.name.clone(), port: None }).collect();
                        let items = v
                            .iter()
                            .map(|i| (if i.name.is_empty() { i.id.clone() } else { i.name.clone() }, format!("{}  ·  {}", i.id, i.private_ip)))
                            .collect();
                        Ok(("inst".into(), choices, items))
                    }),
                )
            } else {
                (
                    "Chọn database (RDS)",
                    Box::new(move || {
                        let v = discover::databases(&profile, &region)?;
                        let choices = v.iter().map(|d| Choice { value: d.host.clone(), name: d.id.clone(), port: Some(d.port) }).collect();
                        let items = v.iter().map(|d| (d.id.clone(), format!("{}:{}", d.host, d.port))).collect();
                        Ok(("rds".into(), choices, items))
                    }),
                )
            }
        }
        _ => return,
    };
    set_picker(ui, title, true, "", vec![]);
    let (weak, pending, title) = (ui.as_weak(), pending.clone(), title.to_string());
    std::thread::spawn(move || {
        let out = job();
        let _ = weak.upgrade_in_event_loop(move |ui| match out {
            Ok((what, choices, items)) => {
                *pending.lock().unwrap() = (what, choices);
                set_picker(&ui, &title, false, "", items);
            }
            Err(e) => {
                pending.lock().unwrap().1.clear();
                set_picker(&ui, &title, false, &e, vec![]);
            }
        });
    });
}

fn pick(ui: &AppWindow, ctl: &Controller, pending: &Pending, i: usize) {
    let g = ui.global::<TunnelForm>();
    let (what, choice) = {
        let p = pending.lock().unwrap();
        match p.1.get(i) {
            Some(c) => (p.0.clone(), c.clone()),
            None => return,
        }
    };
    let fill_ports = |remote_always: bool| {
        if let Some(port) = choice.port {
            if remote_always || g.get_remote().trim().is_empty() {
                g.set_remote(port.to_string().into());
            }
            if g.get_local().trim().is_empty() {
                // Cổng < 1024 cần root: gợi ý cổng cao hơn.
                g.set_local((if port >= 1024 { port } else { port + 10000 }).to_string().into());
            }
        }
    };
    match what.as_str() {
        "ns" => g.set_ns(choice.value.into()),
        "res" => {
            autofill_name(&g, &choice.name);
            g.set_resource(choice.value.into());
            fill_ports(false);
        }
        "inst" => {
            g.set_instance(choice.value.into());
            g.set_instance_name(choice.name.into());
        }
        "rds" => {
            autofill_name(&g, &choice.name);
            g.set_host(choice.value.into());
            fill_ports(true);
        }
        _ => {}
    }
    g.set_picker_open(false);
    // Chọn xong thì quét luôn bước kế tiếp (chỉ lệnh đọc): namespace → service/pod, bastion → RDS.
    match what.as_str() {
        "ns" => scan(ui, ctl, pending, "res"),
        "inst" => scan(ui, ctl, pending, "rds"),
        _ => {}
    }
}

fn open_new(ui: &AppWindow, ctl: &Controller) {
    let g = ui.global::<TunnelForm>();
    let s = ctl.snapshot();
    let sel = s.selected.as_deref().and_then(|n| s.profiles.iter().position(|(p, _)| p.name == n)).unwrap_or(0);
    AUTO_NAME.with(|a| a.borrow_mut().clear());
    g.set_id("".into());
    g.set_name("".into());
    g.set_type_index(0);
    g.set_ctx_index(0);
    g.set_ns("default".into());
    g.set_kind_index(0);
    g.set_resource("".into());
    g.set_profile_index(sel as i32);
    g.set_region(s.profiles.get(sel).map(|(p, _)| p.region.clone().unwrap_or_default()).unwrap_or_default().into());
    g.set_instance("".into());
    g.set_instance_name("".into());
    g.set_filter("".into());
    g.set_host("".into());
    g.set_local("".into());
    g.set_remote("".into());
    g.set_error("".into());
    g.set_open(true);
}

fn open_edit(ui: &AppWindow, ctl: &Controller, id: &str) {
    let g = ui.global::<TunnelForm>();
    let s = ctl.snapshot();
    let Some((t, _)) = s.tunnels.iter().find(|(t, _)| t.id == id) else { return };
    open_new(ui, ctl);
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
                None => g.set_error(format!("Profile \"{profile}\" không còn trong ~/.aws, hãy chọn lại").into()),
            }
            g.set_region(region.clone().into());
            g.set_instance(instance_id.clone().into());
            g.set_instance_name(instance_name.clone().into());
            g.set_host(host.clone().into());
        }
    }
}

fn save(ui: &AppWindow, ctl: &Controller) {
    let g = ui.global::<TunnelForm>();
    // Chỉ nhập một cổng thì dùng cho cả hai (phổ biến nhất: local = đích).
    let (mut local, mut remote) = (g.get_local().to_string(), g.get_remote().to_string());
    match (local.trim().is_empty(), remote.trim().is_empty()) {
        (true, false) => local = remote.clone(),
        (false, true) => remote = local.clone(),
        _ => {}
    }
    let result = (|| {
        let local_port = ops_tunnel::parse_port(&local, "Cổng local")?;
        let remote_port = ops_tunnel::parse_port(&remote, "Cổng đích")?;
        let target = if g.get_type_index() == 1 {
            let (profile, region) = form_profile_region(ui, ctl)?;
            Target::Ssm {
                profile,
                region,
                instance_id: g.get_instance().trim().to_string(),
                instance_name: g.get_instance_name().trim().to_string(),
                host: g.get_host().trim().to_string(),
            }
        } else {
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
    let pending: Pending = Arc::new(Mutex::new((String::new(), Vec::new())));
    {
        let (c, w) = (ctl.clone(), ui.as_weak());
        g.on_new_tunnel(move || {
            if let Some(ui) = w.upgrade() {
                open_new(&ui, &c);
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
    {
        let (c, w, p) = (ctl.clone(), ui.as_weak(), pending.clone());
        g.on_scan(move |what| {
            if let Some(ui) = w.upgrade() {
                scan(&ui, &c, &p, &what);
            }
        });
    }
    {
        let (c, w, p) = (ctl.clone(), ui.as_weak(), pending);
        g.on_pick(move |i| {
            if let Some(ui) = w.upgrade() {
                pick(&ui, &c, &p, i.max(0) as usize);
            }
        });
    }
    let c = ctl.clone();
    g.on_start(move |id| c.start_tunnel(&id));
    let c = ctl.clone();
    g.on_stop(move |id| c.stop_tunnel(&id));
    let c = ctl.clone();
    g.on_remove(move |id| c.delete_tunnel(&id));
}

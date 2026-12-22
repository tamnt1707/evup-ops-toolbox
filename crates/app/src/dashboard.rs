//! Turns Cloudflare statistics into what the charts draw: labels, formatted values and bar ratios.
use ops_cloudflare::{Day, Health, Kind, Query, Ranking, Row, Limit, Metric, Plan, PlanUsage, Series, Stats, Usage, Binding, StatusDay, Span, SecurityEvent};
use ops_core::tr;

const TOP: usize = 6;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bar {
    pub label: String,
    pub value: String,
    /// 0..=1 of the largest bar.
    pub ratio: f32,
    pub peak: bool,
    /// Parts of a whole only: colour slot, fraction of the total, where it starts, donut segment.
    pub slot: i32,
    pub share: f32,
    pub start: f32,
    pub path: String,
}

/// How a chart is drawn, chosen by what the data is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Shape {
    /// Sparse events per day, such as errors.
    #[default]
    Columns,
    /// A ranking of named things.
    Bars,
    /// A volume over the days.
    Area,
    /// Shares of a total.
    Donut,
    /// Shares of a total in one line, for outcomes.
    Stack,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    pub label: String,
    pub value: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chart {
    /// The service tab this chart belongs to.
    pub service: Kind,
    pub title: String,
    pub error: String,
    pub bars: Vec<Bar>,
    pub shape: Shape,
    /// Drawn in the error colour.
    pub bad: bool,
    /// The curve and the surface under it, in a 100 × 100 box.
    pub line: String,
    pub area: String,
    /// The whole, for parts of a whole.
    pub total: String,
}

/// Slots 0..6 are the categorical colours; these have a fixed meaning.
pub const OTHER: i32 = 6;
pub const GOOD: i32 = 10;
pub const WARN: i32 = 11;
pub const BAD: i32 = 12;
const COLOURS: i32 = OTHER;
const SLICES: usize = 5;

/// Keeps one colour per name across the charts of a page.
#[derive(Default)]
struct Colours(Vec<String>);

impl Colours {
    fn pick(&mut self, name: &str, used: &[i32]) -> i32 {
        let at = self.0.iter().position(|n| n == name).unwrap_or_else(|| {
            self.0.push(name.to_string());
            self.0.len() - 1
        }) as i32;
        if at < COLOURS && !used.contains(&at) {
            at
        } else {
            (0..COLOURS).find(|s| !used.contains(s)).unwrap_or(OTHER)
        }
    }
}

/// The biggest slices keep their name; the rest become one "Other".
fn slices(mut items: Vec<(String, u64)>, colours: &mut Colours) -> Vec<(String, u64, i32)> {
    items.retain(|i| i.1 > 0);
    items.sort_by(|a, b| b.1.cmp(&a.1));
    let rest: u64 = items.iter().skip(SLICES).map(|i| i.1).sum();
    items.truncate(SLICES);
    let mut used = Vec::new();
    let mut out: Vec<(String, u64, i32)> = items
        .into_iter()
        .map(|(name, n)| {
            let slot = colours.pick(&name, &used);
            used.push(slot);
            (name, n, slot)
        })
        .collect();
    if rest > 0 {
        out.push((tr!("Other", "Khác"), rest, OTHER));
    }
    out
}

/// A ring segment from `start` for `share` of the circle, clockwise from the top, in a 100 × 100 box.
fn segment(start: f32, share: f32) -> String {
    const OUTER: f32 = 50.0;
    const INNER: f32 = 32.0;
    // A full circle would start where it ends and draw nothing.
    let share = share.min(0.9999);
    let at = |radius: f32, turn: f32| {
        let angle = turn * std::f32::consts::TAU;
        format!("{:.3} {:.3}", 50.0 + radius * angle.sin(), 50.0 - radius * angle.cos())
    };
    let large = i32::from(share > 0.5);
    let end = start + share;
    format!(
        "M {} A {OUTER} {OUTER} 0 {large} 1 {} L {} A {INNER} {INNER} 0 {large} 0 {} Z",
        at(OUTER, start),
        at(OUTER, end),
        at(INNER, end),
        at(INNER, start)
    )
}

fn parts(items: Vec<(String, u64, i32)>, format: fn(u64) -> String) -> (Vec<Bar>, String) {
    let total: u64 = items.iter().map(|i| i.1).sum();
    let mut start = 0.0;
    let bars = items
        .into_iter()
        .map(|(label, n, slot)| {
            let share = n as f32 / total.max(1) as f32;
            let value = format!("{}  ·  {}", format(n), percent(share));
            let bar = Bar { label, value, slot, share, start, path: segment(start, share), ..Bar::default() };
            start += share;
            bar
        })
        .collect();
    (bars, format(total))
}

fn percent(ratio: f32) -> String {
    match f64::from(ratio) * 100.0 {
        p if p == 0.0 => "0%".to_string(),
        p if p < 0.1 => "<0.1%".to_string(),
        p => format!("{p:.1}%"),
    }
}

/// The curve through the days and the surface under it; each day sits in the middle of its column.
fn curve(bars: &[Bar]) -> (String, String) {
    if bars.is_empty() {
        return (String::new(), String::new());
    }
    let x = |i: usize| (i as f32 + 0.5) * 100.0 / bars.len() as f32;
    let points: Vec<String> = bars.iter().enumerate().map(|(i, b)| format!("{:.2} {:.2}", x(i), 100.0 - b.ratio * 100.0)).collect();
    let line = format!("M {}", points.join(" L "));
    let area = format!("{line} L {:.2} 100 L {:.2} 100 Z", x(bars.len() - 1), x(0));
    (line, area)
}

impl Chart {
    fn new(service: Kind, title: String, shape: Shape, bars: Vec<Bar>) -> Chart {
        let (line, area) = if shape == Shape::Area { curve(&bars) } else { Default::default() };
        Chart { service, title, error: String::new(), bars, shape, bad: false, line, area, total: String::new() }
    }

    fn whole(service: Kind, title: String, shape: Shape, items: Vec<(String, u64, i32)>, format: fn(u64) -> String) -> Chart {
        let (bars, total) = parts(items, format);
        Chart { total, ..Chart::new(service, title, shape, bars) }
    }
}

/// 950, 1.2K, 34K, 5.6M.
pub fn compact(n: u64) -> String {
    scaled(n, 1000.0, &["", "K", "M", "B"])
}

pub fn bytes(n: u64) -> String {
    scaled(n, 1024.0, &[" B", " KB", " MB", " GB", " TB"])
}

fn scaled(n: u64, step: f64, units: &[&str]) -> String {
    let mut v = n as f64;
    let mut i = 0;
    while v >= step && i + 1 < units.len() {
        v /= step;
        i += 1;
    }
    if i == 0 || v >= 100.0 {
        format!("{v:.0}{}", units[i])
    } else {
        let s = format!("{v:.1}");
        format!("{}{}", s.strip_suffix(".0").unwrap_or(&s), units[i])
    }
}

fn bars(items: Vec<(String, u64)>, format: fn(u64) -> String) -> Vec<Bar> {
    let max = items.iter().map(|i| i.1).max().unwrap_or(0);
    let mut marked = false;
    items
        .into_iter()
        .map(|(label, n)| {
            let peak = max > 0 && n == max && !marked;
            marked |= peak;
            Bar { label, value: format(n), ratio: if max == 0 { 0.0 } else { n as f32 / max as f32 }, peak, ..Bar::default() }
        })
        .collect()
}

/// "7 days", for titles.
pub fn period(span: Span) -> String {
    match span {
        Span::Day => tr!("24 hours", "24 giờ"),
        Span::Week => tr!("7 days", "7 ngày"),
        Span::Month => tr!("30 days", "30 ngày"),
    }
}

/// "per day", or per hour for the last 24 hours.
fn per(span: Span, what: String) -> String {
    match span.hourly() {
        true => tr!("{what} per hour", "{what} mỗi giờ"),
        false => tr!("{what} per day", "{what} mỗi ngày"),
    }
}

/// "2026-12-18" -> "18/12"; the hour "2026-12-18T14" -> "14h".
fn short_day(date: &str) -> String {
    if let Some(hour) = date.get(11..13) {
        return format!("{hour}h");
    }
    match (date.get(8..10), date.get(5..7)) {
        (Some(d), Some(m)) => format!("{d}/{m}"),
        _ => date.to_string(),
    }
}

fn series(days: &[Day], pick: fn(&Day) -> u64, format: fn(u64) -> String) -> Vec<Bar> {
    bars(days.iter().map(|d| (short_day(&d.date), pick(d))).collect(), format)
}

fn chart<T>(service: Kind, title: String, data: &Result<T, String>, shape: Shape, make: impl FnOnce(&T) -> Vec<Bar>) -> Chart {
    match data {
        Ok(d) => Chart::new(service, title, shape, make(d)),
        Err(e) => Chart { error: e.clone(), ..Chart::new(service, title, shape, Vec::new()) },
    }
}

fn share_chart<T>(service: Kind, title: String, data: &Result<T, String>, format: fn(u64) -> String, items: impl FnOnce(&T) -> Vec<(String, u64)>) -> Chart {
    match data {
        Ok(d) => Chart::whole(service, title, Shape::Donut, slices(items(d), &mut Colours::default()), format),
        Err(e) => Chart { error: e.clone(), ..Chart::new(service, title, Shape::Donut, Vec::new()) },
    }
}

fn tile(label: String, value: Option<String>, note: String) -> Tile {
    Tile { label, value: value.unwrap_or_else(|| "—".into()), note }
}

pub fn tiles(stats: &Stats, span: Span) -> Vec<Tile> {
    let week = tr!("last {} (UTC)", "{} gần nhất (UTC)", period(span));
    let w = stats.workers.as_ref().ok();
    let requests = w.map(|w| w.days.iter().map(|d| d.requests).sum::<u64>());
    let errors = w.map(|w| w.days.iter().map(|d| d.second).sum::<u64>());
    let rate = match (requests, errors) {
        (Some(r), Some(e)) if r > 0 => {
            let p = e as f64 * 100.0 / r as f64;
            tr!("{p:.2}% of requests", "{p:.2}% số request")
        }
        _ => week.clone(),
    };
    let traffic = stats.traffic.as_ref().ok();
    let sent = traffic.map(|t| bytes(t.iter().map(|d| d.second).sum())).unwrap_or_default();
    let storage = stats.storage.as_ref().ok();
    let count = storage.map_or(0, Vec::len);
    vec![
        tile(tr!("Worker requests", "Request Workers"), requests.map(compact), week.clone()),
        tile(tr!("Worker errors", "Lỗi Workers"), errors.map(compact), rate),
        tile(
            tr!("Domain requests", "Request tên miền"),
            traffic.map(|t| compact(t.iter().map(|d| d.requests).sum())),
            if sent.is_empty() { week } else { tr!("{sent} sent", "đã gửi {sent}") },
        ),
        tile(
            tr!("R2 storage", "Dung lượng R2"),
            storage.map(|s| bytes(s.iter().map(|b| b.1).sum())),
            tr!("{count} buckets with data", "{count} bucket có dữ liệu"),
        ),
    ]
}

/// One included amount and how far it is used.
#[derive(Debug, Clone, PartialEq)]
pub struct Meter {
    pub label: String,
    pub value: String,
    /// 0..1, capped.
    pub ratio: f32,
    /// 0 fine, 1 close (70%), 2 nearly or fully used (90%).
    pub level: i32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanView {
    pub title: String,
    pub period: String,
    pub meters: Vec<Meter>,
    /// The other subscriptions.
    pub other: String,
    pub error: String,
}

pub fn plan_view(plan: &Result<PlanUsage, String>) -> PlanView {
    let usage = match plan {
        Ok(u) => u,
        Err(e) => return PlanView { title: tr!("Plan", "Gói dịch vụ"), error: e.clone(), ..PlanView::default() },
    };
    let price = |s: &ops_cloudflare::Subscription| {
        if s.price.is_empty() || s.price == "0" {
            return String::new();
        }
        let every = match s.frequency.as_str() {
            "monthly" => tr!("month", "tháng"),
            "yearly" => tr!("year", "năm"),
            other => other.to_string(),
        };
        format!("  ·  {} {}/{every}", s.price, s.currency)
    };
    let workers = usage.subscriptions.iter().find(|s| s.name.starts_with("Workers"));
    let title = workers.map_or_else(|| "Workers Free".to_string(), |s| format!("{}{}", s.name, price(s)));
    let period = match usage.plan {
        Plan::Paid => {
            let end = workers.map(|s| s.end.clone()).unwrap_or_default();
            tr!("Used since {} · period ends {end}", "Đã dùng từ {} · chu kỳ kết thúc {end}", short_day(&usage.since))
        }
        Plan::Free => tr!("Used today · limits reset daily at 00:00 UTC", "Đã dùng hôm nay · hạn mức đặt lại lúc 00:00 UTC"),
        Plan::Other => tr!("The limits of this plan are not published", "Hạn mức của gói này không được công bố"),
    };
    let meters = usage
        .quotas
        .iter()
        .map(|q| {
            let label = match q.limit {
                Limit::WorkerRequests => tr!("Workers requests", "Request Workers"),
                Limit::WorkerCpuMs => tr!("Workers CPU time (ms)", "Thời gian CPU Workers (ms)"),
                Limit::D1RowsRead => tr!("D1 rows read", "Dòng D1 đọc"),
                Limit::D1RowsWritten => tr!("D1 rows written", "Dòng D1 ghi"),
                Limit::DurableObjectRequests => tr!("Durable Objects requests", "Request Durable Objects"),
                Limit::KvReads => tr!("KV reads", "Lượt đọc KV"),
                Limit::KvWrites => tr!("KV writes", "Lượt ghi KV"),
                Limit::KvDeletes => tr!("KV deletes", "Lượt xoá KV"),
                Limit::KvLists => tr!("KV lists", "Lượt liệt kê KV"),
            };
            let ratio = q.used as f64 / q.included.max(1) as f64;
            let level = if ratio >= 0.9 { 2 } else { i32::from(ratio >= 0.7) };
            let value = format!("{} / {}  ·  {}", compact(q.used), compact(q.included), percent(ratio as f32));
            Meter { label, value, ratio: ratio.min(1.0) as f32, level }
        })
        .collect();
    let other: Vec<String> = usage.subscriptions.iter().filter(|s| !s.name.starts_with("Workers")).map(|s| format!("{}{}", s.name, price(s))).collect();
    let other = if other.is_empty() { String::new() } else { tr!("Also subscribed: {}", "Gói khác: {}", other.join(", ")) };
    PlanView { title, period, meters, other, error: usage.errors.join("\n") }
}

/// Column charts of one resource.
pub fn usage_charts(kind: Kind, usage: &Usage, span: Span) -> Vec<Chart> {
    usage
        .series
        .iter()
        .map(|Series { metric, days }| {
            let (title, format, bad): (String, fn(u64) -> String, bool) = match metric {
                Metric::Requests if kind == Kind::D1 => (per(span, tr!("Queries", "Truy vấn")), compact, false),
                Metric::Requests => (per(span, tr!("Requests", "Request")), compact, false),
                Metric::Errors => (per(span, tr!("Errors", "Lỗi")), compact, true),
                Metric::Bytes => (per(span, tr!("Data served", "Dữ liệu đã gửi")), bytes, false),
                Metric::RowsRead => (per(span, tr!("Rows read", "Số dòng đọc")), compact, false),
                Metric::RowsWritten => (per(span, tr!("Rows written", "Số dòng ghi")), compact, false),
                Metric::Operations => (per(span, tr!("Operations", "Số thao tác")), compact, false),
                Metric::CpuMs => (per(span, tr!("CPU time (ms)", "Thời gian CPU (ms)")), compact, false),
            };
            let bars = bars(days.iter().map(|(d, n)| (short_day(d), *n)).collect(), format);
            let shape = if *metric == Metric::Errors { Shape::Columns } else { Shape::Area };
            Chart { bad, ..Chart::new(kind, title, shape, bars) }
        })
        .collect()
}

const SQL_SHOWN: usize = 300;

/// Per query: the SQL on one line, what it costs, and its share of the heaviest one.
pub fn query_lines(queries: &[Query]) -> Vec<Meter> {
    let max = queries.iter().map(|q| q.rows_read).max().unwrap_or(0).max(1);
    queries
        .iter()
        .map(|q| {
            let mut sql = q.sql.split_whitespace().collect::<Vec<_>>().join(" ");
            if let Some((cut, _)) = sql.char_indices().nth(SQL_SHOWN) {
                sql.truncate(cut);
                sql.push('…');
            }
            // Many rows for each call usually means a missing index.
            let each = q.rows_read / q.calls.max(1);
            let mut cost = tr!(
                "{} rows read  ·  {} calls  ·  {} per call  ·  {:.1} ms",
                "{} dòng đọc  ·  {} lần gọi  ·  {} mỗi lần  ·  {:.1} ms",
                compact(q.rows_read),
                compact(q.calls),
                compact(each),
                q.ms
            );
            if q.rows_written > 0 {
                cost.push_str(&tr!("  ·  {} rows written", "  ·  {} dòng ghi", compact(q.rows_written)));
            }
            Meter { label: sql, value: cost, ratio: q.rows_read as f32 / max as f32, level: 0 }
        })
        .collect()
}

/// CPU time fields and, when any request did not succeed, a chart of why.
pub fn health(h: &Health) -> (Vec<(String, String)>, Option<Chart>) {
    let ms = |us: u64| format!("{:.1} ms", us as f64 / 1000.0);
    let mut fields = Vec::new();
    if let Some((p50, p99)) = h.cpu_us {
        fields.push((tr!("CPU time, median", "Thời gian CPU, trung vị"), ms(p50)));
        fields.push((tr!("CPU time, p99", "Thời gian CPU, p99"), ms(p99)));
    }
    let mut outcomes: Vec<(String, u64)> = h.outcomes.iter().filter(|o| o.1 > 0).cloned().collect();
    outcomes.sort_by_key(|o| (o.0 != "success", std::cmp::Reverse(o.1)));
    let items: Vec<(String, u64, i32)> = outcomes
        .into_iter()
        .map(|(status, n)| {
            let (label, slot) = match status.as_str() {
                "success" => (tr!("Succeeded", "Thành công"), GOOD),
                "exceededResources" => (tr!("Over CPU or memory", "Quá CPU hoặc bộ nhớ"), BAD),
                "scriptThrewException" => (tr!("Exception", "Exception"), BAD),
                "internalError" => (tr!("Cloudflare error", "Lỗi Cloudflare"), BAD),
                "clientDisconnected" => (tr!("Client left", "Client ngắt"), OTHER),
                "responseStreamDisconnected" => (tr!("Stream cut off", "Stream bị cắt"), WARN),
                _ => (status.clone(), WARN),
            };
            (label, n, slot)
        })
        .collect();
    let chart = (!items.is_empty()).then(|| Chart::whole(Kind::Workers, tr!("Request outcomes", "Kết quả request"), Shape::Stack, items, compact));
    (fields, chart)
}

/// Charts comparing the resources of one tab.
pub fn tab_charts(kind: Kind, rows: &[Row], rankings: &Result<Vec<Ranking>, String>, span: Span) -> Vec<Chart> {
    // Shares of a total read as a ring; rates and counts that are compared read as bars.
    let mut colours = Colours::default();
    let ranked = |title: String, items: Vec<(String, u64)>, format: fn(u64) -> String, bad: bool| Chart {
        bad,
        ..Chart::new(kind, title, Shape::Bars, bars(items.into_iter().take(TOP).collect(), format))
    };
    let mut donut = |title: String, items: Vec<(String, u64)>, format: fn(u64) -> String| Chart::whole(kind, title, Shape::Donut, slices(items, &mut colours), format);
    let mut out = Vec::new();
    // What the list itself says.
    let listed = |key: &str| {
        let mut items: Vec<(String, u64)> = rows
            .iter()
            .filter_map(|r| Some((r.title.clone(), r.info.iter().find(|f| f.0 == key)?.1.parse().ok()?)))
            .collect();
        items.sort_by(|a, b| b.1.cmp(&a.1));
        items
    };
    if kind == Kind::D1 && !rows.is_empty() {
        out.push(donut(tr!("Database size", "Dung lượng database"), listed("file_size"), bytes));
        out.push(ranked(tr!("Tables per database", "Số bảng mỗi database"), listed("num_tables"), compact, false));
    }
    if kind == Kind::Tunnels && !rows.is_empty() {
        let mut states = std::collections::BTreeMap::<String, u64>::new();
        rows.iter().for_each(|r| *states.entry(r.detail.clone()).or_default() += 1);
        out.push(donut(tr!("Tunnels by status", "Tunnel theo trạng thái"), states.into_iter().collect(), compact));
    }
    let rankings = match rankings {
        Ok(r) => r,
        Err(e) => {
            out.push(Chart { error: e.clone(), ..ranked(tr!("Usage, last {}", "Mức dùng {} qua", period(span)), Vec::new(), compact, false) });
            return out;
        }
    };
    // Analytics name a resource by id or by name; a deleted one is only known by that key.
    let row = |key: &str| rows.iter().find(|r| r.id == key || r.title == key);
    let name = |key: &str| match row(key) {
        Some(r) => r.title.clone(),
        None if key.len() >= 32 => key.chars().take(8).chain(['…']).collect(),
        None => key.to_string(),
    };
    for r in rankings {
        let (title, format, bad): (String, fn(u64) -> String, bool) = match r.metric {
            Metric::CpuMs => (tr!("CPU time (ms), {}", "Thời gian CPU (ms), {}", period(span)), compact, false),
            Metric::Errors => (tr!("Errors, {}", "Lỗi, {}", period(span)), compact, true),
            Metric::Requests => (tr!("Requests, {}", "Request, {}", period(span)), compact, false),
            Metric::Bytes => (tr!("Data served, {}", "Dữ liệu đã gửi, {}", period(span)), bytes, false),
            Metric::RowsRead => (tr!("Rows read, {}", "Dòng đọc, {}", period(span)), compact, false),
            Metric::RowsWritten => (tr!("Rows written, {}", "Dòng ghi, {}", period(span)), compact, false),
            Metric::Operations => (tr!("Operations, {}", "Số thao tác, {}", period(span)), compact, false),
        };
        // Domains: only those in the list, so both ways of connecting show the same ones.
        let listed_only = kind == Kind::Zones;
        let items: Vec<(String, u64)> = r.items.iter().filter(|(k, _)| !listed_only || row(k).is_some()).map(|(k, n)| (name(k), *n)).collect();
        out.push(match r.metric {
            Metric::CpuMs | Metric::Errors => ranked(title, items, format, bad),
            _ => donut(title, items, format),
        });
    }
    out
}

/// Response codes of the listed domains, or of one of them.
pub fn status_charts(days: &Result<Vec<StatusDay>, String>, zones: &[Row], only: Option<&str>, span: Span) -> Vec<Chart> {
    let title = tr!("Response codes, {}", "Mã phản hồi, {}", period(span));
    let days = match days {
        Ok(d) => d,
        Err(e) => return vec![Chart { error: e.clone(), ..Chart::new(Kind::Zones, title, Shape::Stack, Vec::new()) }],
    };
    let wanted = |zone: &str| only.map_or_else(|| zones.iter().any(|z| z.id == zone), |id| id == zone);
    let days: Vec<&StatusDay> = days.iter().filter(|d| wanted(&d.zone)).collect();
    let total = |class: u8| days.iter().filter(|d| d.class == class).map(|d| d.requests).sum::<u64>();
    let classes = [
        (2, tr!("2xx success", "2xx thành công"), GOOD),
        (3, tr!("3xx redirect", "3xx chuyển hướng"), OTHER),
        (4, tr!("4xx client error", "4xx lỗi phía gọi"), WARN),
        (5, tr!("5xx server error", "5xx lỗi máy chủ"), BAD),
        (1, tr!("1xx upgrade", "1xx nâng cấp kết nối"), 0),
    ];
    let parts: Vec<(String, u64, i32)> = classes.into_iter().map(|(class, label, slot)| (label, total(class), slot)).filter(|p| p.1 > 0).collect();
    let mut out = vec![Chart::whole(Kind::Zones, title, Shape::Stack, parts, compact)];

    // Every day of the week has a column, with or without errors.
    let failed: Vec<(String, u64)> = span
        .labels()
        .iter()
        .map(|date| (short_day(date), days.iter().filter(|d| d.class == 5 && &d.date == date).map(|d| d.requests).sum()))
        .collect();
    let errors = Chart::new(Kind::Zones, per(span, tr!("Server errors (5xx)", "Lỗi máy chủ (5xx)")), Shape::Columns, bars(failed, compact));
    out.push(Chart { bad: true, ..errors });

    if only.is_none() && zones.len() > 1 {
        for (class, title) in [(5, tr!("5xx by domain", "5xx theo domain")), (4, tr!("4xx by domain", "4xx theo domain"))] {
            let mut by: Vec<(String, u64)> = zones
                .iter()
                .map(|z| (z.title.clone(), days.iter().filter(|d| d.class == class && d.zone == z.id).map(|d| d.requests).sum()))
                .filter(|z: &(String, u64)| z.1 > 0)
                .collect();
            by.sort_by(|a, b| b.1.cmp(&a.1));
            by.truncate(TOP);
            out.push(Chart { bad: class == 5, ..Chart::new(Kind::Zones, title, Shape::Bars, bars(by, compact)) });
        }
    }
    out
}

/// What the security rules did to the listed domains, or to one of them.
pub fn security_charts(events: &Result<Vec<SecurityEvent>, String>, zones: &[Row], only: Option<&str>, span: Span) -> Vec<Chart> {
    let title = tr!("Security actions, {}", "Hành động bảo mật, {}", period(span));
    let events = match events {
        Ok(e) => e,
        Err(e) => return vec![Chart { error: e.clone(), ..Chart::new(Kind::Zones, title, Shape::Donut, Vec::new()) }],
    };
    let wanted = |zone: &str| only.map_or_else(|| zones.iter().any(|z| z.id == zone), |id| id == zone);
    let events: Vec<&SecurityEvent> = events.iter().filter(|e| wanted(&e.zone)).collect();
    if events.is_empty() {
        return vec![Chart::new(Kind::Zones, title, Shape::Donut, Vec::new())];
    }
    let totals = |key: &dyn Fn(&SecurityEvent) -> String| {
        let mut map = std::collections::BTreeMap::<String, u64>::new();
        events.iter().for_each(|e| *map.entry(key(e)).or_default() += e.requests);
        let mut list: Vec<(String, u64)> = map.into_iter().collect();
        list.sort_by(|a, b| b.1.cmp(&a.1));
        list
    };
    let mut out = vec![Chart::whole(Kind::Zones, title, Shape::Donut, slices(totals(&|e| e.action.clone()), &mut Colours::default()), compact)];
    let days: Vec<(String, u64)> = span.labels().iter().map(|d| (short_day(d), events.iter().filter(|e| &e.date == d).map(|e| e.requests).sum())).collect();
    out.push(Chart { bad: true, ..Chart::new(Kind::Zones, per(span, tr!("Security events", "Sự kiện bảo mật")), Shape::Columns, bars(days, compact)) });
    let mut paths = totals(&|e| e.path.clone());
    paths.truncate(TOP);
    out.push(Chart::new(Kind::Zones, tr!("Most targeted paths", "Đường dẫn bị nhắm nhiều nhất"), Shape::Bars, bars(paths, compact)));
    if only.is_none() && zones.len() > 1 {
        let mut by = totals(&|e| zones.iter().find(|z| z.id == e.zone).map_or_else(String::new, |z| z.title.clone()));
        by.truncate(TOP);
        out.push(Chart::new(Kind::Zones, tr!("Security events by domain", "Sự kiện bảo mật theo domain"), Shape::Bars, bars(by, compact)));
    }
    out
}

/// What the Worker `script` uses, then who calls it: (name, what is behind it).
/// `title` turns a target id into the resource's name.
pub fn uses(script: &str, all: &[(String, Vec<Binding>)], title: impl Fn(Kind, &str) -> Option<String>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let own = all.iter().find(|w| w.0 == script);
    for b in own.into_iter().flat_map(|w| &w.1) {
        let resource = |label: &str, kind: Option<Kind>| {
            let known = kind.and_then(|k| title(k, &b.target));
            let target = known.unwrap_or_else(|| if b.class.is_empty() { b.target.clone() } else { b.class.clone() });
            if target.is_empty() { label.to_string() } else { format!("{label}  ·  {target}") }
        };
        let what = match b.kind.as_str() {
            "d1" => resource("D1", Some(Kind::D1)),
            "kv_namespace" => resource("KV", Some(Kind::Kv)),
            "r2_bucket" => resource("R2", None),
            "queue" => resource("Queue", None),
            "durable_object_namespace" => resource("Durable Object", Some(Kind::DurableObjects)),
            "service" => resource("Worker", None),
            "secret_text" | "secret_key" => "Secret".to_string(),
            "plain_text" | "json" => tr!("Variable", "Biến"),
            other => other.to_string(),
        };
        out.push((b.name.clone(), what));
    }
    // Resources first, then variables and secrets.
    out.sort_by_key(|(name, what)| (what == "Secret", !what.contains('·'), name.clone()));
    for (caller, bindings) in all {
        for b in bindings.iter().filter(|b| b.kind == "service" && b.target == script && caller != script) {
            out.push((caller.clone(), tr!("calls this Worker as {}", "gọi Worker này qua {}", b.name)));
        }
    }
    out
}

/// The Workers bound to one resource: (Worker, the name it uses).
pub fn used_by(kind: Kind, row: &Row, all: &[(String, Vec<Binding>)]) -> Vec<(String, String)> {
    let (wanted, target) = match kind {
        Kind::D1 => ("d1", &row.id),
        Kind::Kv => ("kv_namespace", &row.id),
        Kind::DurableObjects => ("durable_object_namespace", &row.id),
        Kind::R2 => ("r2_bucket", &row.title),
        Kind::Queues => ("queue", &row.title),
        _ => return Vec::new(),
    };
    all.iter()
        .flat_map(|(worker, list)| list.iter().filter(move |b| b.kind == wanted && &b.target == target).map(move |b| (worker.clone(), b.name.clone())))
        .collect()
}

/// A raw field as a readable label and value; `None` for fields that only add noise.
pub fn field(key: &str, value: &str) -> Option<(String, String)> {
    if key.starts_with("plan.") && !["plan.name", "plan.price", "plan.currency", "plan.frequency"].contains(&key) {
        return None;
    }
    let mut label = key.replace(['_', '.'], " ");
    if let Some(first) = label.get(0..1).map(str::to_uppercase) {
        label.replace_range(0..1, &first);
    }
    let value = match value.parse::<u64>() {
        Ok(n) if key.ends_with("size") || key.ends_with("bytes") => bytes(n),
        // "2026-12-18T07:14:00.5Z" -> "2026-12-18 07:14"
        _ if value.len() > 16 && value.as_bytes()[4] == b'-' && value.as_bytes()[10] == b'T' => value[..16].replace('T', " "),
        _ => value.to_string(),
    };
    Some((label, value))
}

pub fn charts(stats: &Stats, span: Span) -> Vec<Chart> {
    let errors = chart(Kind::Workers, per(span, tr!("Worker errors", "Lỗi Workers")), &stats.workers, Shape::Columns, |w| series(&w.days, |d| d.second, compact));
    vec![
        chart(Kind::Workers, per(span, tr!("Worker requests", "Request Workers")), &stats.workers, Shape::Area, |w| series(&w.days, |d| d.requests, compact)),
        Chart { bad: true, ..errors },
        chart(Kind::Zones, per(span, tr!("Domain requests", "Request tên miền")), &stats.traffic, Shape::Area, |t| series(t, |d| d.requests, compact)),
        chart(Kind::Zones, per(span, tr!("Data served", "Dữ liệu đã gửi")), &stats.traffic, Shape::Area, |t| series(t, |d| d.second, bytes)),
        share_chart(Kind::Workers, tr!("Requests by Worker", "Request theo Worker"), &stats.workers, compact, |w| w.top.clone()),
        share_chart(Kind::R2, tr!("R2 storage by bucket", "Dung lượng R2 theo bucket"), &stats.storage, bytes, |s| s.clone()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ops_cloudflare::Workers;

    #[test]
    fn plan_meters_warn_as_they_fill() {
        use ops_cloudflare::Quota;
        let quota = |used| Quota { limit: Limit::WorkerRequests, used, included: 1000 };
        let usage = PlanUsage { plan: Plan::Free, subscriptions: Vec::new(), since: "2026-12-18".into(), quotas: [0, 700, 1500].map(quota).to_vec(), errors: Vec::new() };
        let view = plan_view(&Ok(usage));
        assert_eq!(view.title, "Workers Free");
        assert_eq!(view.meters.iter().map(|m| (m.level, m.ratio)).collect::<Vec<_>>(), [(0, 0.0), (1, 0.7), (2, 1.0)]);
        assert_eq!(view.meters[2].value, "1.5K / 1K  ·  150.0%");
        assert_eq!(plan_view(&Err("denied".into())).error, "denied");
    }

    #[test]
    fn queries_and_health_read_well() {
        let long = format!("SELECT\n   {}", "é".repeat(400));
        let q = Query { sql: long, calls: 4, rows_read: 2000, rows_written: 0, ms: 0.25 };
        let m = query_lines(&[q]).remove(0);
        let (sql, cost) = (m.label, m.value);
        assert_eq!(m.ratio, 1.0);
        assert!(sql.starts_with("SELECT é") && sql.ends_with('…') && sql.chars().count() == SQL_SHOWN + 1);
        assert_eq!(cost, "2K rows read  ·  4 calls  ·  500 per call  ·  0.2 ms");

        let h = Health { outcomes: vec![("success".into(), 96), ("exceededResources".into(), 1), ("clientDisconnected".into(), 3)], cpu_us: Some((2193, 11201)) };
        let (fields, chart) = health(&h);
        assert_eq!(fields[1].1, "11.2 ms");
        let bars = chart.unwrap().bars;
        assert_eq!((bars[0].label.as_str(), bars[0].value.as_str(), bars[0].slot), ("Succeeded", "96  ·  96.0%", GOOD));
        assert_eq!(bars.iter().map(|b| b.slot).collect::<Vec<_>>(), [GOOD, OTHER, BAD]);
        assert!((bars[2].start - 0.99).abs() < 1e-6);
        assert!(health(&Health::default()).1.is_none());
    }

    #[test]
    fn a_tab_compares_its_resources_by_name() {
        let row = |id: &str, title: &str, size: &str| Row { id: id.into(), title: title.into(), detail: "healthy".into(), info: vec![("file_size".into(), size.into())] };
        let rows = [row("a", "small", "10"), row("b", "big", "2048")];
        let rankings = Ok(vec![Ranking { metric: Metric::RowsRead, items: vec![("b".into(), 9), ("0123456789abcdef0123456789abcdef".into(), 3), ("gone-bucket".into(), 2)] }]);
        let c = tab_charts(Kind::D1, &rows, &rankings, Span::Week);
        assert_eq!(c[0].bars[0].label, "big");
        assert_eq!(c[2].bars.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(), ["big", "01234567…", "gone-bucket"]);
        assert_eq!(tab_charts(Kind::Tunnels, &rows, &Ok(Vec::new()), Span::Week)[0].bars[0].value, "2  ·  100.0%");
        assert_eq!(tab_charts(Kind::Kv, &[], &Err("denied".into()), Span::Week)[0].error, "denied");
    }

    #[test]
    fn parts_fold_into_other_and_keep_their_colour() {
        let mut colours = Colours::default();
        let items = |names: &[&str]| names.iter().enumerate().map(|(i, n)| (n.to_string(), 100 - i as u64)).collect::<Vec<_>>();
        let first = slices(items(&["a", "b", "c", "d", "e", "f", "g"]), &mut colours);
        assert_eq!(first.len(), SLICES + 1);
        assert_eq!((first[5].0.as_str(), first[5].1, first[5].2), ("Other", 95 + 94, OTHER));
        let second = slices(items(&["c", "a"]), &mut colours);
        assert_eq!((second[0].2, second[1].2), (first[2].2, first[0].2));

        let full = segment(0.0, 1.0);
        assert!(full.starts_with("M 50.000 0.000 A") && full.ends_with('Z'), "{full}");
    }

    #[test]
    fn a_curve_goes_through_the_middle_of_each_day() {
        let (line, area) = curve(&bars(vec![("a".into(), 5), ("b".into(), 10)], compact));
        assert_eq!(line, "M 25.00 50.00 L 75.00 0.00");
        assert_eq!(area, "M 25.00 50.00 L 75.00 0.00 L 75.00 100 L 25.00 100 Z");
    }

    fn bound(kind: &str, name: &str, target: &str) -> Binding {
        Binding { kind: kind.into(), name: name.into(), target: target.into(), class: String::new() }
    }

    #[test]
    fn links_read_in_both_directions() {
        let all = vec![
            ("api".to_string(), vec![bound("secret_text", "KEY", ""), bound("d1", "DB", "d1-id")]),
            ("web".to_string(), vec![bound("service", "API", "api"), bound("d1", "DATA", "d1-id")]),
        ];
        let title = |_: Kind, id: &str| (id == "d1-id").then(|| "main-db".to_string());
        assert_eq!(
            uses("api", &all, title),
            [("DB".to_string(), "D1  ·  main-db".to_string()), ("KEY".to_string(), "Secret".to_string()), ("web".to_string(), "calls this Worker as API".to_string())]
        );
        let row = Row { id: "d1-id".into(), title: "main-db".into(), detail: String::new(), info: Vec::new() };
        assert_eq!(used_by(Kind::D1, &row, &all), [("api".to_string(), "DB".to_string()), ("web".to_string(), "DATA".to_string())]);
        assert!(used_by(Kind::Zones, &row, &all).is_empty());
    }

    #[test]
    fn status_codes_count_only_listed_domains() {
        let zone = Row { id: "z1".into(), title: "a.example".into(), detail: String::new(), info: Vec::new() };
        let date = Span::Week.labels().pop().unwrap();
        let day = |zone: &str, class, requests| StatusDay { zone: zone.into(), date: date.clone(), class, requests };
        let c = status_charts(&Ok(vec![day("z1", 2, 9), day("z1", 5, 1), day("other", 5, 50)]), &[zone], None, Span::Week);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].bars.iter().map(|b| (b.slot, b.share)).collect::<Vec<_>>(), [(GOOD, 0.9), (BAD, 0.1)]);
        assert_eq!((c[1].bars.len(), c[1].bars.last().unwrap().value.as_str()), (7, "1"));
    }

    #[test]
    fn fields_are_readable() {
        let f = |k, v| field(k, v).map(|(l, v)| format!("{l}={v}"));
        assert_eq!(f("file_size", "2048").unwrap(), "File size=2 KB");
        assert_eq!(f("created_at", "2026-12-04T10:20:30Z").unwrap(), "Created at=2026-12-04 10:20");
        assert_eq!(f("read_replication.mode", "auto").unwrap(), "Read replication mode=auto");
        assert_eq!(f("plan.legacy_id", "free"), None);
    }

    #[test]
    fn formats_compact_numbers_and_bytes() {
        assert_eq!([compact(950), compact(1200), compact(34_000), compact(5_600_000)], ["950", "1.2K", "34K", "5.6M"]);
        assert_eq!([bytes(0), bytes(1536), bytes(3 * 1024 * 1024)], ["0 B", "1.5 KB", "3 MB"]);
    }

    #[test]
    fn bars_scale_to_the_peak_and_a_failed_part_keeps_its_error() {
        let day = |date: &str, requests| Day { date: date.into(), requests, second: 0 };
        let stats = Stats {
            workers: Ok(Workers { days: vec![day("2026-12-17", 5), day("2026-12-18", 10)], top: vec![("api".into(), 15)] }),
            traffic: Err("no permission".into()),
            storage: Ok(vec![]),
        };
        let c = charts(&stats, Span::Week);
        assert_eq!(c[0].bars[0], Bar { label: "17/12".into(), value: "5".into(), ratio: 0.5, ..Bar::default() });
        assert!(c[0].bars[1].peak && c[1].bars.iter().all(|b| b.ratio == 0.0 && !b.peak));
        assert_eq!(c[2].error, "no permission");
        assert_eq!(c.iter().filter(|c| c.service == Kind::Workers).count(), 3);
        let t = tiles(&stats, Span::Week);
        assert_eq!((t[0].value.as_str(), t[2].value.as_str(), t[3].value.as_str()), ("15", "—", "0 B"));
    }
}

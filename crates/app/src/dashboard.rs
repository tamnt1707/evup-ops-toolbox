//! Turns Cloudflare statistics into what the charts draw: labels, formatted values and bar ratios.
use ops_cloudflare::{Day, Kind, Metric, Series, Stats, Usage};
use ops_core::tr;

const TOP: usize = 6;

#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub label: String,
    pub value: String,
    /// 0..=1 of the largest bar.
    pub ratio: f32,
    pub peak: bool,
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
    /// Horizontal bars (named things) instead of columns (days).
    pub horizontal: bool,
    /// Drawn in the error colour.
    pub bad: bool,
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
            Bar { label, value: format(n), ratio: if max == 0 { 0.0 } else { n as f32 / max as f32 }, peak }
        })
        .collect()
}

/// "2026-12-18" -> "18/12".
fn short_day(date: &str) -> String {
    match (date.get(8..10), date.get(5..7)) {
        (Some(d), Some(m)) => format!("{d}/{m}"),
        _ => date.to_string(),
    }
}

fn series(days: &[Day], pick: fn(&Day) -> u64, format: fn(u64) -> String) -> Vec<Bar> {
    bars(days.iter().map(|d| (short_day(&d.date), pick(d))).collect(), format)
}

fn chart<T>(service: Kind, title: String, data: &Result<T, String>, horizontal: bool, bad: bool, make: impl FnOnce(&T) -> Vec<Bar>) -> Chart {
    let (error, bars) = match data {
        Ok(d) => (String::new(), make(d)),
        Err(e) => (e.clone(), Vec::new()),
    };
    Chart { service, title, error, bars, horizontal, bad }
}

fn tile(label: String, value: Option<String>, note: String) -> Tile {
    Tile { label, value: value.unwrap_or_else(|| "—".into()), note }
}

pub fn tiles(stats: &Stats) -> Vec<Tile> {
    let week = tr!("last 7 days (UTC)", "7 ngày gần nhất (UTC)");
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

/// Column charts of one resource.
pub fn usage_charts(kind: Kind, usage: &Usage) -> Vec<Chart> {
    usage
        .series
        .iter()
        .map(|Series { metric, days }| {
            let (title, format, bad): (String, fn(u64) -> String, bool) = match metric {
                Metric::Requests if kind == Kind::D1 => (tr!("Queries per day", "Truy vấn mỗi ngày"), compact, false),
                Metric::Requests => (tr!("Requests per day", "Request mỗi ngày"), compact, false),
                Metric::Errors => (tr!("Errors per day", "Lỗi mỗi ngày"), compact, true),
                Metric::Bytes => (tr!("Data served per day", "Dữ liệu đã gửi mỗi ngày"), bytes, false),
                Metric::RowsRead => (tr!("Rows read per day", "Số dòng đọc mỗi ngày"), compact, false),
                Metric::RowsWritten => (tr!("Rows written per day", "Số dòng ghi mỗi ngày"), compact, false),
                Metric::Operations => (tr!("Operations per day", "Số thao tác mỗi ngày"), compact, false),
            };
            let bars = bars(days.iter().map(|(d, n)| (short_day(d), *n)).collect(), format);
            Chart { service: kind, title, error: String::new(), bars, horizontal: false, bad }
        })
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

pub fn charts(stats: &Stats) -> Vec<Chart> {
    vec![
        chart(Kind::Workers, tr!("Worker requests per day", "Request Workers mỗi ngày"), &stats.workers, false, false, |w| {
            series(&w.days, |d| d.requests, compact)
        }),
        chart(Kind::Workers, tr!("Worker errors per day", "Lỗi Workers mỗi ngày"), &stats.workers, false, true, |w| {
            series(&w.days, |d| d.second, compact)
        }),
        chart(Kind::Zones, tr!("Domain requests per day", "Request tên miền mỗi ngày"), &stats.traffic, false, false, |t| {
            series(t, |d| d.requests, compact)
        }),
        chart(Kind::Zones, tr!("Data served per day", "Dữ liệu đã gửi mỗi ngày"), &stats.traffic, false, false, |t| {
            series(t, |d| d.second, bytes)
        }),
        chart(Kind::Workers, tr!("Busiest Workers", "Workers nhiều request nhất"), &stats.workers, true, false, |w| {
            bars(w.top.iter().take(TOP).cloned().collect(), compact)
        }),
        chart(Kind::R2, tr!("Largest R2 buckets", "Bucket R2 lớn nhất"), &stats.storage, true, false, |s| {
            bars(s.iter().take(TOP).cloned().collect(), bytes)
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ops_cloudflare::Workers;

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
        let c = charts(&stats);
        assert_eq!(c[0].bars[0], Bar { label: "17/12".into(), value: "5".into(), ratio: 0.5, peak: false });
        assert!(c[0].bars[1].peak && c[1].bars.iter().all(|b| b.ratio == 0.0 && !b.peak));
        assert_eq!(c[2].error, "no permission");
        assert_eq!(c.iter().filter(|c| c.service == Kind::Workers).count(), 3);
        let t = tiles(&stats);
        assert_eq!((t[0].value.as_str(), t[2].value.as_str(), t[3].value.as_str()), ("15", "—", "0 B"));
    }
}

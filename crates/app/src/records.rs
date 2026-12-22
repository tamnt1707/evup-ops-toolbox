//! Lists the Cloudflare page shows line by line: log events, deployments and certificates.
use ops_cloudflare::{stamp, Certificate, Deployment};
use ops_core::tr;
use serde_json::Value;

/// Days left from which a certificate is pointed out.
const CLOSE: i64 = 14;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LogLine {
    /// When and which Worker.
    pub title: String,
    /// What happened, in one line.
    pub detail: String,
    pub bad: bool,
    /// Everything known about the event, (name, value).
    pub fields: Vec<(String, String)>,
}

fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(_) | Value::Array(_) => serde_json::to_string_pretty(v).unwrap_or_default(),
        other => other.to_string(),
    }
}

fn log_line(event: &Value) -> LogLine {
    let text = |key: &str| event.get(key).map(shown).unwrap_or_default();
    let when = event["time_ms"].as_u64().map(stamp).unwrap_or_default();
    let request = [text("method"), text("path"), text("status")].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    let said = ["message", "error", "exception", "cron"].iter().map(|k| text(k)).find(|t| !t.is_empty()).unwrap_or_default();
    let detail = [text("outcome"), request, said].into_iter().filter(|p| !p.is_empty() && p != "ok").collect::<Vec<_>>().join("  ·  ");
    let mut fields: Vec<(String, String)> = event.as_object().into_iter().flatten().filter(|f| f.0 != "time_ms").map(|(k, v)| (k.clone(), shown(v))).collect();
    fields.sort_by_key(|f| f.0 == "stack" || f.0 == "fields");
    LogLine {
        title: [when, text("worker")].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("  ·  "),
        detail: detail.lines().next().unwrap_or("").to_string(),
        bad: text("level") == "error" || ["exception", "exceededCpu", "exceededMemory"].contains(&text("outcome").as_str()),
        fields,
    }
}

/// Newest first.
pub fn log_lines(events: &[Value]) -> Vec<LogLine> {
    let mut events: Vec<&Value> = events.iter().collect();
    events.sort_by_key(|e| std::cmp::Reverse(e["time_ms"].as_u64()));
    events.into_iter().map(log_line).collect()
}

/// "certificate ends in 70 days", marked when it is close.
pub fn expiry(days_left: i64) -> String {
    match days_left {
        d if d < 0 => tr!("⚠ certificate expired", "⚠ chứng chỉ đã hết hạn"),
        d if d <= CLOSE => tr!("⚠ certificate ends in {d} days", "⚠ chứng chỉ còn {d} ngày"),
        d => tr!("certificate ends in {d} days", "chứng chỉ còn {d} ngày"),
    }
}

/// (what it is, when it ends and what it covers)
pub fn certificate_lines(certificates: &[Certificate]) -> Vec<(String, String)> {
    certificates
        .iter()
        .map(|c| {
            let ends = tr!("ends {}", "hết hạn {}", c.expires);
            // A replaced pack stays listed; only one in use is worth a warning.
            let left = if c.status == "active" { expiry(c.days_left) } else { c.status.clone() };
            (format!("{}  ·  {}", c.kind, c.hosts.join(", ")), format!("{ends}  ·  {left}"))
        })
        .collect()
}

/// (when and from where, which version and why)
pub fn deployment_lines(deployments: &[Deployment]) -> Vec<(String, String)> {
    deployments
        .iter()
        .map(|d| {
            let when: String = d.at.chars().take(16).collect::<String>().replace('T', " ");
            let versions = d
                .versions
                .iter()
                .map(|(id, share)| if d.versions.len() == 1 { id.clone() } else { format!("{id} {share}%") })
                .collect::<Vec<_>>()
                .join(" + ");
            let detail = [versions, d.message.clone(), d.author.clone()].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("  ·  ");
            (format!("{when}  ·  {}", d.source), detail)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_log_event_reads_in_one_line_and_keeps_every_field() {
        let older = json!({"time_ms": 0, "worker": "api", "outcome": "ok", "method": "GET", "path": "/a", "status": 200});
        let newer = json!({"time_ms": 3_600_000, "worker": "api", "level": "error", "outcome": "exception", "message": "boom\nat x", "stack": "at x", "fields": {"n": 1}});
        let lines = log_lines(&[older, newer]);
        assert_eq!((lines[0].title.as_str(), lines[0].detail.as_str(), lines[0].bad), ("1970-01-01 01:00:00  ·  api", "exception  ·  boom", true));
        assert_eq!((lines[1].detail.as_str(), lines[1].bad), ("GET /a 200", false));
        assert_eq!(lines[0].fields.last().map(|f| f.0.as_str()), Some("stack"));
        assert!(!lines[0].fields.iter().any(|f| f.0 == "time_ms"));
    }

    #[test]
    fn close_and_past_certificates_are_marked() {
        assert!(expiry(-1).starts_with('⚠') && expiry(14).starts_with('⚠') && !expiry(15).starts_with('⚠'));
        let old = Certificate { kind: "universal".into(), status: "expired".into(), hosts: vec!["a".into()], expires: "2020-01-01".into(), days_left: -9 };
        assert_eq!(certificate_lines(&[old])[0].1, "ends 2020-01-01  ·  expired");
    }
}

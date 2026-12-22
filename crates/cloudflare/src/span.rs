//! The period the statistics cover. Queries are written for days; for 24 hours they are
//! rewritten here to group by hour, so each query exists once.
use crate::stats::date;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Span {
    /// The last 24 hours, one point per hour.
    Day,
    #[default]
    Week,
    Month,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn hour(secs: u64) -> String {
    format!("{}T{:02}", date(secs / 86_400), secs / 3_600 % 24)
}

/// "2026-12-22 14:03:05" (UTC) for milliseconds since 1970.
pub fn stamp(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{} {:02}:{:02}:{:02}", date(secs / 86_400), secs / 3_600 % 24, secs / 60 % 60, secs % 60)
}

impl Span {
    pub const ALL: [Span; 3] = [Span::Day, Span::Week, Span::Month];

    pub fn name(self) -> &'static str {
        match self {
            Span::Day => "24h",
            Span::Week => "7d",
            Span::Month => "30d",
        }
    }

    pub fn from_name(name: &str) -> Option<Span> {
        Span::ALL.into_iter().find(|s| s.name() == name)
    }

    pub fn hourly(self) -> bool {
        self == Span::Day
    }

    pub fn hours(self) -> u32 {
        match self {
            Span::Day => 24,
            Span::Week => 7 * 24,
            Span::Month => 30 * 24,
        }
    }

    fn labels_at(self, secs: u64) -> Vec<String> {
        match self {
            Span::Day => (0..24).rev().map(|i| hour(secs.saturating_sub(i * 3_600))).collect(),
            _ => (0..u64::from(self.hours() / 24)).rev().map(|i| date((secs / 86_400).saturating_sub(i))).collect(),
        }
    }

    /// The points of a chart, oldest first, ending now (UTC): "2026-12-22" or "2026-12-22T14".
    pub fn labels(self) -> Vec<String> {
        self.labels_at(now())
    }

    /// A timestamp as Cloudflare writes it, cut down to the label it belongs to.
    pub(crate) fn bucket(self, raw: &str) -> String {
        let cut: String = raw.chars().take(if self.hourly() { 13 } else { 10 }).collect();
        cut.replace(' ', "T")
    }

    /// First and last moment covered, for `cf analytics sql` and `Time` variables.
    pub(crate) fn range(self) -> (String, String) {
        let labels = self.labels();
        let (first, last) = (labels.first().cloned().unwrap_or_default(), labels.last().cloned().unwrap_or_default());
        match self.hourly() {
            true => (format!("{first}:00:00Z"), format!("{last}:59:59Z")),
            false => (format!("{first}T00:00:00Z"), format!("{last}T23:59:59Z")),
        }
    }

    /// The `$from` and `$to` of a GraphQL query written with `Date!` variables.
    pub(crate) fn graphql_range(self) -> (String, String) {
        match self.hourly() {
            true => self.range(),
            false => {
                let labels = self.labels();
                (labels.first().cloned().unwrap_or_default(), labels.last().cloned().unwrap_or_default())
            }
        }
    }

    pub(crate) fn graphql(self, query: &str) -> String {
        if !self.hourly() {
            return query.to_string();
        }
        let query = query.replace("Date!", "Time!").replace("date_geq", "datetime_geq").replace("date_leq", "datetime_leq");
        // The zone totals have a dataset of their own per hour.
        match query.contains("httpRequests1dGroups") {
            true => query.replace("httpRequests1dGroups", "httpRequests1hGroups").replace("dimensions { date", "dimensions { date: datetime"),
            false => query.replace("dimensions { date", "dimensions { date: datetimeHour"),
        }
    }

    pub(crate) fn sql(self, query: &str) -> String {
        if !self.hourly() {
            return query.to_string();
        }
        ["timestamp", "usageReportTimestamp"].iter().fold(query.to_string(), |q, column| {
            q.replace(&format!("toDate({column}) AS day"), &format!("toStartOfHour({column}) AS day"))
        })
    }

    /// Turn every `date` or `day` of an answer into a label.
    pub(crate) fn relabel(self, v: &mut Value, key: &str) {
        match v {
            Value::Object(o) => o.iter_mut().for_each(|(k, v)| match v {
                Value::String(s) if k == key => *s = self.bucket(s),
                other => self.relabel(other, key),
            }),
            Value::Array(a) => a.iter_mut().for_each(|x| self.relabel(x, key)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels_end_now_and_count_hours_or_days() {
        // 2026-12-22 01:30:00 UTC
        let at = 20_809 * 86_400 + 5_400;
        let day = Span::Day.labels_at(at);
        assert_eq!((day.len(), day[0].as_str(), day[23].as_str()), (24, "2026-12-21T02", "2026-12-22T01"));
        assert_eq!(Span::Week.labels_at(at).first().map(String::as_str), Some("2026-12-16"));
        assert_eq!(Span::Month.labels_at(at).len(), 30);
        assert_eq!(stamp(at * 1000 + 999), "2026-12-22 01:30:00");
    }

    #[test]
    fn hourly_queries_are_rewritten_and_answers_get_the_same_labels() {
        let q = "query($from: Date!) { a(filter: {date_geq: $from, date_leq: $to}) { dimensions { date scriptName } } }";
        let out = Span::Day.graphql(q);
        assert!(out.contains("Time!") && out.contains("datetime_geq") && out.contains("date: datetimeHour scriptName"), "{out}");
        assert_eq!(Span::Week.graphql(q), q);
        let zones = Span::Day.graphql("x: httpRequests1dGroups(filter: {date_geq: $from}) { dimensions { date } }");
        assert!(zones.contains("httpRequests1hGroups") && zones.contains("date: datetime }"), "{zones}");
        assert!(Span::Day.sql("SELECT toDate(timestamp) AS day").contains("toStartOfHour(timestamp) AS day"));
        let mut v = json!({"rows": [{"dimensions": {"date": "2026-12-21T07:00:00Z"}}, {"date": "2026-12-21 07:00:00"}]});
        Span::Day.relabel(&mut v, "date");
        assert_eq!((v["rows"][0]["dimensions"]["date"].as_str(), v["rows"][1]["date"].as_str()), (Some("2026-12-21T07"), Some("2026-12-21T07")));
    }

    #[test]
    fn a_day_of_cf_figures_is_asked_and_counted_by_the_hour() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("cf");
        let hour = Span::Day.labels().pop().unwrap().replace('T', " ");
        let script = format!("#!/bin/sh\necho \"$*\" > {}/args\necho '{{\"data\":[{{\"day\":\"{hour}:00:00\",\"scriptName\":\"api\",\"requests\":4,\"errors\":1}}]}}'\n", d.path().display());
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shell = crate::Shell { path: "/usr/bin:/bin".into(), cwd: d.path().into() };
        let cf = crate::Cf { shell, bin: bin.to_string_lossy().into_owned(), span: Span::Day };
        let w = cf.workers_stats("a1").unwrap();
        assert_eq!((w.days.len(), w.days[23].requests, w.days[23].second), (24, 4, 1));
        assert!(std::fs::read_to_string(d.path().join("args")).unwrap().contains("toStartOfHour(timestamp) AS day"));
    }
}

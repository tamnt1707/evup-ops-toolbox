//! Usage statistics from the GraphQL Analytics API. These are POSTed queries, never mutations.
use crate::client::{check_id, Client};
use ops_core::tr;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DAYS: u64 = 7;
/// GraphQL caps the number of zones in one `zoneTag_in` filter.
const MAX_ZONES: usize = 10;

/// One day of a series; `second` is errors for Workers and bytes for domain traffic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Day {
    pub date: String,
    pub requests: u64,
    pub second: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workers {
    pub days: Vec<Day>,
    /// (script, requests), busiest first.
    pub top: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub workers: Result<Workers, String>,
    pub traffic: Result<Vec<Day>, String>,
    /// (bucket, bytes), largest first.
    pub storage: Result<Vec<(String, u64)>, String>,
}

/// "YYYY-MM-DD" for a day number counted from 1970-01-01 (civil-from-days algorithm).
fn date(days: u64) -> String {
    let z = days as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The last `DAYS` days, oldest first, ending today (UTC).
fn window() -> Vec<String> {
    let today = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() / 86_400).unwrap_or(0);
    (0..DAYS).rev().map(|i| date(today.saturating_sub(i))).collect()
}

/// Permission failures get an actionable message; anything else is passed through.
fn explain(message: &str, permission: &str) -> String {
    let m = message.to_lowercase();
    if m.contains("not authorized") || m.contains("does not have access") || m.contains("permission") {
        tr!(
            "The token lacks the permission {permission}",
            "Token thiếu quyền {permission}"
        )
    } else {
        message.to_string()
    }
}

fn num(v: &Value, group: &str, key: &str) -> u64 {
    v.get(group).and_then(|g| g.get(key)).and_then(Value::as_u64).unwrap_or(0)
}

fn dim<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get("dimensions").and_then(|d| d.get(key)).and_then(Value::as_str).unwrap_or("")
}

/// Every requested day appears, with zeros where there is no data.
fn by_day(dates: &[String], rows: &[Value], second: (&str, &str)) -> Vec<Day> {
    dates
        .iter()
        .map(|d| {
            let same = rows.iter().filter(|r| dim(r, "date") == d);
            let (requests, other) =
                same.fold((0, 0), |a, r| (a.0 + num(r, "sum", "requests"), a.1 + num(r, second.0, second.1)));
            Day { date: d.clone(), requests, second: other }
        })
        .collect()
}

fn ranked(map: BTreeMap<String, u64>) -> Vec<(String, u64)> {
    let mut v: Vec<_> = map.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

impl Client {
    /// `permission` is the one this query needs, named in the error shown to the user.
    fn graphql(&self, query: &str, variables: Value, permission: &str) -> Result<Value, String> {
        let v = self.post_query("/graphql", &json!({ "query": query, "variables": variables }))?;
        match v.get("errors").and_then(|e| e.get(0)).and_then(|e| e.get("message")).and_then(Value::as_str) {
            Some(m) => Err(explain(m, permission)),
            None => Ok(v),
        }
    }

    fn account_rows(&self, account: &str, body: &str, dates: &[String]) -> Result<Vec<Value>, String> {
        check_id(account)?;
        let query = format!(
            "query($account: string!, $from: Date!, $to: Date!) {{ viewer {{ accounts(filter: {{accountTag: $account}}) {{ rows: {body} }} }} }}"
        );
        let variables = json!({ "account": account, "from": dates.first(), "to": dates.last() });
        let v = self.graphql(&query, variables, "Account → Account Analytics → Read")?;
        Ok(v.pointer("/data/viewer/accounts/0/rows").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    fn workers(&self, account: &str, dates: &[String]) -> Result<Workers, String> {
        let rows = self.account_rows(
            account,
            "workersInvocationsAdaptive(limit: 10000, filter: {date_geq: $from, date_leq: $to}) { sum { requests errors } dimensions { date scriptName } }",
            dates,
        )?;
        let mut top = BTreeMap::new();
        for r in &rows {
            *top.entry(dim(r, "scriptName").to_string()).or_insert(0) += num(r, "sum", "requests");
        }
        Ok(Workers { days: by_day(dates, &rows, ("sum", "errors")), top: ranked(top) })
    }

    fn storage(&self, account: &str, dates: &[String]) -> Result<Vec<(String, u64)>, String> {
        let rows = self.account_rows(
            account,
            "r2StorageAdaptiveGroups(limit: 10000, filter: {date_geq: $from, date_leq: $to}) { max { payloadSize } dimensions { date bucketName } }",
            dates,
        )?;
        // Storage is a level, not a flow: take each bucket's newest day.
        let mut newest: BTreeMap<String, (String, u64)> = BTreeMap::new();
        for r in &rows {
            let (bucket, day, size) = (dim(r, "bucketName").to_string(), dim(r, "date").to_string(), num(r, "max", "payloadSize"));
            let e = newest.entry(bucket).or_insert_with(|| (day.clone(), size));
            if day > e.0 || (day == e.0 && size > e.1) {
                *e = (day, size);
            }
        }
        Ok(ranked(newest.into_iter().map(|(k, (_, v))| (k, v)).collect()))
    }

    fn traffic(&self, zones: &[String], dates: &[String]) -> Result<Vec<Day>, String> {
        let mut rows = Vec::new();
        for chunk in zones.chunks(MAX_ZONES) {
            chunk.iter().try_for_each(|z| check_id(z))?;
            let v = self.graphql(
                "query($zones: [string!], $from: Date!, $to: Date!) { viewer { zones(filter: {zoneTag_in: $zones}) { rows: httpRequests1dGroups(limit: 100, filter: {date_geq: $from, date_leq: $to}) { sum { requests bytes } dimensions { date } } } } }",
                json!({ "zones": chunk, "from": dates.first(), "to": dates.last() }),
                "Zone → Analytics → Read",
            )?;
            for zone in v.pointer("/data/viewer/zones").and_then(Value::as_array).into_iter().flatten() {
                rows.extend(zone.get("rows").and_then(Value::as_array).cloned().unwrap_or_default());
            }
        }
        Ok(by_day(dates, &rows, ("sum", "bytes")))
    }

    /// Statistics of the last `DAYS` days. Each part fails on its own.
    pub fn stats(&self, account: &str, zones: &[String]) -> Stats {
        let dates = window();
        std::thread::scope(|s| {
            let w = s.spawn(|| self.workers(account, &dates));
            let t = s.spawn(|| self.traffic(zones, &dates));
            let storage = self.storage(account, &dates);
            let lost = || tr!("internal error", "lỗi nội bộ");
            Stats {
                workers: w.join().unwrap_or_else(|_| Err(lost())),
                traffic: t.join().unwrap_or_else(|_| Err(lost())),
                storage,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates_from_day_numbers() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(20_805), "2026-12-18");
        assert_eq!(date(19_782), "2024-02-29");
        assert_eq!(window().len() as u64, DAYS);
    }

    #[test]
    fn names_the_missing_permission_only_for_permission_errors() {
        let e = explain("zones [abc] are not authorized", "Zone → Analytics → Read");
        assert_eq!(e, "The token lacks the permission Zone → Analytics → Read");
        assert_eq!(explain("unknown field \"x\"", "p"), "unknown field \"x\"");
    }

    #[test]
    fn sums_by_day_and_fills_missing_days() {
        let rows = [
            json!({"sum": {"requests": 5, "errors": 1}, "dimensions": {"date": "d2", "scriptName": "a"}}),
            json!({"sum": {"requests": 7, "errors": 0}, "dimensions": {"date": "d2", "scriptName": "b"}}),
        ];
        let days = by_day(&["d1".into(), "d2".into()], &rows, ("sum", "errors"));
        assert_eq!((days[0].requests, days[0].second), (0, 0));
        assert_eq!((days[1].requests, days[1].second), (12, 1));
    }
}

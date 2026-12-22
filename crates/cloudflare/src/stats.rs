//! Usage statistics: from the GraphQL Analytics API (POSTed queries, never mutations), or from
//! `cf analytics sql` when `cf` is the login.
use crate::cli::Cf;
use crate::client::{check_id, checked, Client, Kind};
use ops_core::tr;
use serde_json::{json, Value};
use std::collections::BTreeMap;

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
pub struct Series {
    pub metric: Metric,
    /// (date, value), one per day of the window.
    pub days: Vec<(String, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Requests,
    Errors,
    Bytes,
    RowsRead,
    RowsWritten,
    Operations,
    CpuMs,
}

/// What `cf analytics` knows about one resource.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub series: Vec<Series>,
    /// Current levels, e.g. ("bytes", 1024), ("objects", 3).
    pub levels: Vec<(&'static str, u64)>,
    /// Why the levels are missing, when Cloudflare refused that part.
    pub warning: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub workers: Result<Workers, String>,
    pub traffic: Result<Vec<Day>, String>,
    /// (bucket, bytes), largest first.
    pub storage: Result<Vec<(String, u64)>, String>,
}

/// "YYYY-MM-DD" for a day number counted from 1970-01-01 (civil-from-days algorithm).
pub(crate) fn date(days: u64) -> String {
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

fn workers_from(dates: &[String], rows: &[Value]) -> Workers {
    let mut top = BTreeMap::new();
    for r in rows {
        *top.entry(dim(r, "scriptName").to_string()).or_insert(0) += num(r, "sum", "requests");
    }
    Workers { days: by_day(dates, rows, ("sum", "errors")), top: ranked(top) }
}

/// Storage is a level, not a flow: take each bucket's newest day.
fn storage_from(rows: &[Value]) -> Vec<(String, u64)> {
    let mut newest: BTreeMap<String, (String, u64)> = BTreeMap::new();
    for r in rows {
        let (bucket, day, size) = (dim(r, "bucketName").to_string(), dim(r, "date").to_string(), num(r, "max", "payloadSize"));
        let e = newest.entry(bucket).or_insert_with(|| (day.clone(), size));
        if day > e.0 || (day == e.0 && size > e.1) {
            *e = (day, size);
        }
    }
    ranked(newest.into_iter().map(|(k, (_, v))| (k, v)).collect())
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

    /// A query written for days, run over the chosen span.
    pub(crate) fn spanned(&self, query: &str, variables: Value) -> Result<Value, String> {
        let mut v = self.post_query("/graphql", &json!({ "query": self.span.graphql(query), "variables": variables }))?;
        self.span.relabel(&mut v, "date");
        Ok(v)
    }

    /// Like `account_rows`, over the chosen span.
    pub(crate) fn span_rows(&self, account: &str, body: &str) -> Result<Vec<Value>, String> {
        check_id(account)?;
        let query = format!(
            "query($account: string!, $from: Date!, $to: Date!) {{ viewer {{ accounts(filter: {{accountTag: $account}}) {{ rows: {body} }} }} }}"
        );
        let (from, to) = self.span.graphql_range();
        let v = self.spanned(&query, json!({ "account": account, "from": from, "to": to }))?;
        if let Some(m) = v["errors"][0]["message"].as_str() {
            return Err(explain(m, "Account → Account Analytics → Read"));
        }
        Ok(v.pointer("/data/viewer/accounts/0/rows").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    pub(crate) fn account_rows(&self, account: &str, body: &str, dates: &[String]) -> Result<Vec<Value>, String> {
        check_id(account)?;
        let query = format!(
            "query($account: string!, $from: Date!, $to: Date!) {{ viewer {{ accounts(filter: {{accountTag: $account}}) {{ rows: {body} }} }} }}"
        );
        let variables = json!({ "account": account, "from": dates.first(), "to": dates.last() });
        let v = self.graphql(&query, variables, "Account → Account Analytics → Read")?;
        Ok(v.pointer("/data/viewer/accounts/0/rows").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    fn workers_on(&self, account: &str, dates: &[String]) -> Result<Workers, String> {
        let rows = self.span_rows(
            account,
            "workersInvocationsAdaptive(limit: 10000, filter: {date_geq: $from, date_leq: $to}) { sum { requests errors } dimensions { date scriptName } }",
        )?;
        Ok(workers_from(dates, &rows))
    }

    fn storage_on(&self, account: &str) -> Result<Vec<(String, u64)>, String> {
        let rows = self.span_rows(
            account,
            "r2StorageAdaptiveGroups(limit: 10000, filter: {date_geq: $from, date_leq: $to}) { max { payloadSize } dimensions { date bucketName } }",
        )?;
        Ok(storage_from(&rows))
    }

    fn traffic_on(&self, zones: &[String], dates: &[String]) -> Result<Vec<Day>, String> {
        let mut rows = Vec::new();
        for chunk in zones.chunks(MAX_ZONES) {
            chunk.iter().try_for_each(|z| check_id(z))?;
            let (from, to) = self.span.graphql_range();
            let v = self.spanned(
                "query($zones: [string!], $from: Date!, $to: Date!) { viewer { zones(filter: {zoneTag_in: $zones}) { rows: httpRequests1dGroups(limit: 100, filter: {date_geq: $from, date_leq: $to}) { sum { requests bytes } dimensions { date } } } } }",
                json!({ "zones": chunk, "from": from, "to": to }),
            )?;
            if let Some(m) = v["errors"][0]["message"].as_str() {
                return Err(explain(m, "Zone → Analytics → Read"));
            }
            for zone in v.pointer("/data/viewer/zones").and_then(Value::as_array).into_iter().flatten() {
                rows.extend(zone.get("rows").and_then(Value::as_array).cloned().unwrap_or_default());
            }
        }
        Ok(by_day(dates, &rows, ("sum", "bytes")))
    }

    // Statistics over the span, one call per part so a page only asks for what it shows.

    pub fn workers_stats(&self, account: &str) -> Result<Workers, String> {
        self.workers_on(account, &self.span.labels())
    }

    pub fn traffic_stats(&self, zones: &[String]) -> Result<Vec<Day>, String> {
        self.traffic_on(zones, &self.span.labels())
    }

    pub fn storage_stats(&self, account: &str) -> Result<Vec<(String, u64)>, String> {
        self.storage_on(account)
    }

    /// Daily figures of one resource. `id` is the script or bucket name for Workers and R2.
    pub fn usage(&self, account: &str, kind: Kind, id: &str) -> Result<Usage, String> {
        check_id(account)?;
        let id = checked(id)?;
        let dates = self.span.labels();
        // All resources of a dataset in one answer; ours are picked here, so the id never enters the query.
        let rows = |node: &str, fields: &str, key: &str| -> Result<Vec<Value>, String> {
            let body = format!("{node}(limit: 10000, filter: {{date_geq: $from, date_leq: $to}}) {{ {fields} }}");
            Ok(self.span_rows(account, &body)?.into_iter().filter(|r| dim(r, key) == id).collect())
        };
        let daily = |rows: &[Value], metric: Metric, fields: &[&str]| Series {
            metric,
            days: dates
                .iter()
                .map(|d| (d.clone(), rows.iter().filter(|r| dim(r, "date") == d).map(|r| fields.iter().map(|f| count(&r["sum"], f)).sum::<u64>()).sum()))
                .collect(),
        };
        // The newest reading of a storage dataset; its failure must not hide the daily figures.
        let newest = |usage: &mut Usage, read: Result<Vec<Value>, String>, names: &[(&'static str, &str)]| match read {
            Ok(rows) => {
                if let Some(last) = rows.iter().max_by_key(|r| dim(r, "date").to_string()) {
                    usage.levels = names.iter().map(|(name, field)| (*name, count(&last["max"], field))).collect();
                }
            }
            Err(e) => usage.warning = e,
        };
        let only = |series| Usage { series, ..Usage::default() };
        Ok(match kind {
            Kind::Workers => {
                let r = rows("workersInvocationsAdaptive", "sum { requests errors } dimensions { date scriptName }", "scriptName")?;
                only(vec![daily(&r, Metric::Requests, &["requests"]), daily(&r, Metric::Errors, &["errors"])])
            }
            Kind::Zones => {
                let days = self.traffic_on(&[id.to_string()], &dates)?;
                only(vec![
                    Series { metric: Metric::Requests, days: days.iter().map(|d| (d.date.clone(), d.requests)).collect() },
                    Series { metric: Metric::Bytes, days: days.iter().map(|d| (d.date.clone(), d.second)).collect() },
                ])
            }
            Kind::D1 => {
                let r = rows("d1AnalyticsAdaptiveGroups", "sum { readQueries writeQueries rowsRead rowsWritten } dimensions { date databaseId }", "databaseId")?;
                only(vec![
                    daily(&r, Metric::Requests, &["readQueries", "writeQueries"]),
                    daily(&r, Metric::RowsRead, &["rowsRead"]),
                    daily(&r, Metric::RowsWritten, &["rowsWritten"]),
                ])
            }
            Kind::R2 => {
                let r = rows("r2OperationsAdaptiveGroups", "sum { requests } dimensions { date bucketName actionType }", "bucketName")?;
                let mut u = only(vec![daily(&r, Metric::Operations, &["requests"])]);
                let stored = rows("r2StorageAdaptiveGroups", "max { payloadSize objectCount } dimensions { date bucketName }", "bucketName");
                newest(&mut u, stored, &[("bytes", "payloadSize"), ("objects", "objectCount")]);
                u
            }
            Kind::Kv => {
                let r = rows("kvOperationsAdaptiveGroups", "sum { requests } dimensions { date namespaceId actionType }", "namespaceId")?;
                let mut u = only(vec![daily(&r, Metric::Operations, &["requests"])]);
                let stored = rows("kvStorageAdaptiveGroups", "max { byteCount keyCount } dimensions { date namespaceId }", "namespaceId");
                newest(&mut u, stored, &[("bytes", "byteCount"), ("keys", "keyCount")]);
                u
            }
            Kind::Queues => {
                let r = rows("queueMessageOperationsAdaptiveGroups", "sum { billableOperations } dimensions { date queueId }", "queueId")?;
                only(vec![daily(&r, Metric::Operations, &["billableOperations"])])
            }
            Kind::DurableObjects => {
                let r = rows("durableObjectsInvocationsAdaptiveGroups", "sum { requests } dimensions { date namespaceId status }", "namespaceId")?;
                let failed: Vec<Value> = r.iter().filter(|r| crate::ranking::failed(dim(r, "status"))).cloned().collect();
                only(vec![daily(&r, Metric::Requests, &["requests"]), daily(&failed, Metric::Errors, &["requests"])])
            }
            Kind::Pages | Kind::Tunnels => Usage::default(),
        })
    }
}

// The SQL API applies the sample weights to count and sum itself.
const WORKERS_SQL: &str = "SELECT toDate(timestamp) AS day, scriptName, count() AS requests, \
     countIf(status != 'success' AND status != 'clientDisconnected' AND status != 'responseStreamDisconnected') AS errors \
     FROM events.workersInvocations GROUP BY day, scriptName ORDER BY day LIMIT 10000";
const TRAFFIC_SQL: &str = "SELECT toDate(timestamp) AS day, count() AS requests, sum(edgeResponseBytes) AS bytes \
     FROM events.httpRequests WHERE requestSource = 'eyeball' GROUP BY day ORDER BY day LIMIT 100";
const STORAGE_SQL: &str = "SELECT bucketName, toDate(usageReportTimestamp) AS day, max(payloadSizeBytes) AS bytes \
     FROM states.r2CombinedStorage GROUP BY bucketName, day ORDER BY day LIMIT 10000";

/// SQL numbers may arrive as integers, floats or strings.
pub(crate) fn count(v: &Value, key: &str) -> u64 {
    let Some(n) = v.get(key) else { return 0 };
    n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)).or_else(|| n.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

/// Turn a SQL row into the shape of a GraphQL one, so both sources are summed the same way.
fn grouped(r: &Value) -> Value {
    json!({
        "dimensions": { "date": r.get("day"), "scriptName": r.get("scriptName"), "bucketName": r.get("bucketName") },
        "sum": { "requests": count(r, "requests"), "errors": count(r, "errors"), "bytes": count(r, "bytes") },
        "max": { "payloadSize": count(r, "bytes") },
    })
}

impl Cf {
    fn rows_on(&self, account: &str, sql: &str) -> Result<Vec<Value>, String> {
        check_id(account)?;
        let (from, to) = self.span.range();
        Ok(self.query(account, None, sql, &from, &to)?.iter().map(grouped).collect())
    }

    // The same statistics as `Client`; traffic covers every zone of the account.

    pub fn workers_stats(&self, account: &str) -> Result<Workers, String> {
        Ok(workers_from(&self.span.labels(), &self.rows_on(account, WORKERS_SQL)?))
    }

    pub fn traffic_stats(&self, account: &str) -> Result<Vec<Day>, String> {
        Ok(by_day(&self.span.labels(), &self.rows_on(account, TRAFFIC_SQL)?, ("sum", "bytes")))
    }

    pub fn storage_stats(&self, account: &str) -> Result<Vec<(String, u64)>, String> {
        Ok(storage_from(&self.rows_on(account, STORAGE_SQL)?))
    }

    /// Daily figures of one resource. `id` is the script or bucket name for Workers and R2.
    pub fn usage(&self, account: &str, kind: Kind, id: &str) -> Result<Usage, String> {
        check_id(account)?;
        let id = checked(id)?;
        let dates = self.span.labels();
        let (from, to) = self.span.range();
        let zone = (kind == Kind::Zones).then_some(id);
        let run = |sql: String| self.query(account, zone, &sql, &from, &to);
        // One query per dataset: each column after `day` becomes a series.
        let daily = |table: &str, key: &str, columns: &[(Metric, &str)]| -> Result<Vec<Series>, String> {
            let select: Vec<String> = columns.iter().enumerate().map(|(i, (_, c))| format!("{c} AS v{i}")).collect();
            // A domain is selected by the request scope instead of a condition.
            let filter = if key.is_empty() { "requestSource = 'eyeball'".to_string() } else { format!("{key} = '{id}'") };
            let rows = run(format!(
                "SELECT toDate(timestamp) AS day, {} FROM {table} WHERE {filter} GROUP BY day ORDER BY day LIMIT 100",
                select.join(", ")
            ))?;
            Ok(columns
                .iter()
                .enumerate()
                .map(|(i, (metric, _))| {
                    let name = format!("v{i}");
                    let value = |d: &str| rows.iter().filter(|r| r.get("day").and_then(Value::as_str) == Some(d)).map(|r| count(r, &name)).sum();
                    Series { metric: *metric, days: dates.iter().map(|d| (d.clone(), value(d))).collect() }
                })
                .collect())
        };
        // The newest reading of a storage dataset; its failure must not hide the daily figures.
        let newest = |usage: &mut Usage, sql: String, names: &[&'static str]| match run(sql) {
            Ok(rows) => {
                usage.levels = rows.first().map_or_else(Vec::new, |r| names.iter().map(|n| (*n, count(r, n))).collect());
            }
            Err(e) => usage.warning = e,
        };
        const REQUESTS: &str = "count()";
        const ERRORS: &str = "countIf(status != 'success' AND status != 'clientDisconnected' AND status != 'responseStreamDisconnected')";
        let only = |series| Usage { series, ..Usage::default() };
        Ok(match kind {
            Kind::Workers => only(daily("events.workersInvocations", "scriptName", &[(Metric::Requests, REQUESTS), (Metric::Errors, ERRORS)])?),
            Kind::Zones => only(daily("events.httpRequests", "", &[(Metric::Requests, REQUESTS), (Metric::Bytes, "sum(edgeResponseBytes)")])?),
            Kind::D1 => only(daily(
                "events.d1Queries",
                "databaseId",
                &[(Metric::Requests, REQUESTS), (Metric::RowsRead, "sum(rowsRead)"), (Metric::RowsWritten, "sum(rowsWritten)")],
            )?),
            Kind::R2 => {
                let mut u = only(daily("events.r2CombinedOperations", "bucketName", &[(Metric::Operations, REQUESTS)])?);
                newest(
                    &mut u,
                    format!("SELECT toDate(usageReportTimestamp) AS day, max(payloadSizeBytes) AS bytes, max(objectCount) AS objects FROM states.r2CombinedStorage WHERE bucketName = '{id}' GROUP BY day ORDER BY day DESC LIMIT 1"),
                    &["bytes", "objects"],
                );
                u
            }
            Kind::Kv => {
                let mut u = only(daily("events.kvRequests", "namespaceId", &[(Metric::Operations, REQUESTS)])?);
                newest(
                    &mut u,
                    format!("SELECT toDate(timestamp) AS day, max(storedBytes) AS bytes, max(keyCount) AS keys FROM states.kvStorage WHERE namespaceId = '{id}' GROUP BY day ORDER BY day DESC LIMIT 1"),
                    &["bytes", "keys"],
                );
                u
            }
            Kind::Queues => only(daily("events.queuesMessages", "queueId", &[(Metric::Operations, "sum(numBillableOperations)")])?),
            Kind::DurableObjects => only(daily("events.durableObjectsInvocations", "namespaceId", &[(Metric::Requests, REQUESTS), (Metric::Errors, ERRORS)])?),
            Kind::Pages | Kind::Tunnels => Usage::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Span;

    #[test]
    fn builds_the_charts_from_cf_sql_rows() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("cf");
        let today = Span::Week.labels().pop().unwrap();
        let script = format!(
            r#"#!/bin/sh
case "$*" in
  *workersInvocations*) echo '{{"data":[{{"day":"{today}","scriptName":"api","requests":10,"errors":2}},{{"day":"{today}","scriptName":"web","requests":"30","errors":0}}]}}';;
  *httpRequests*) echo '{{"data":[{{"day":"{today}","requests":7,"bytes":700.0}}]}}';;
  *) echo '┌ Error' >&2; echo '│ no access' >&2; exit 1;;
esac
"#
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shell = crate::cli::Shell { path: "/usr/bin:/bin".into(), cwd: d.path().into() };
        let cf = Cf { shell, bin: bin.to_string_lossy().into_owned(), span: Default::default() };
        let s = Stats { workers: cf.workers_stats("a1"), traffic: cf.traffic_stats("a1"), storage: cf.storage_stats("a1") };
        let w = s.workers.unwrap();
        assert_eq!(w.top, [("web".to_string(), 30), ("api".to_string(), 10)]);
        assert_eq!(w.days.last().unwrap(), &Day { date: today.clone(), requests: 40, second: 2 });
        assert_eq!(s.traffic.unwrap().last().unwrap(), &Day { date: today, requests: 7, second: 700 });
        assert_eq!(s.storage.unwrap_err(), "no access");
    }

    #[test]
    fn formats_dates_from_day_numbers() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(20_805), "2026-12-18");
        assert_eq!(date(19_782), "2024-02-29");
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

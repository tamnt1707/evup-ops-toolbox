use crate::Span;
use ops_core::tr;
use serde_json::Value;
use std::time::Duration;

pub const API_BASE: &str = "https://api.cloudflare.com/client/v4";
const MAX_PAGES: u64 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub detail: String,
    /// Every readable field the list returned, for the detail view.
    pub info: Vec<(String, String)>,
}

/// One group of services; an error here (e.g. missing permission) does not break the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub kind: Kind,
    pub rows: Result<Vec<Row>, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Zones,
    Workers,
    Pages,
    D1,
    R2,
    Kv,
    Queues,
    DurableObjects,
    Tunnels,
}

impl Kind {
    pub const ALL: [Kind; 9] = [
        Kind::Zones,
        Kind::Workers,
        Kind::Pages,
        Kind::D1,
        Kind::R2,
        Kind::Kv,
        Kind::Queues,
        Kind::DurableObjects,
        Kind::Tunnels,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Kind::Zones => "Domain",
            Kind::Workers => "Workers",
            Kind::Pages => "Pages",
            Kind::D1 => "D1",
            Kind::R2 => "R2",
            Kind::Kv => "KV",
            Kind::Queues => "Queues",
            Kind::DurableObjects => "Durable Objects",
            Kind::Tunnels => "Tunnel",
        }
    }

    /// The "Read" permission the token needs for this group.
    pub fn permission(self) -> &'static str {
        match self {
            Kind::Zones => "Zone → Zone → Read",
            Kind::Workers => "Account → Workers Scripts → Read",
            Kind::Pages => "Account → Cloudflare Pages → Read",
            Kind::D1 => "Account → D1 → Read",
            Kind::R2 => "Account → Workers R2 Storage → Read",
            Kind::Kv => "Account → Workers KV Storage → Read",
            Kind::Queues => "Account → Queues → Read",
            Kind::DurableObjects => "Account → Workers Scripts → Read",
            Kind::Tunnels => "Account → Cloudflare Tunnel → Read",
        }
    }

    fn path(self, account: &str) -> (String, Option<u32>) {
        let a = format!("/accounts/{account}");
        match self {
            Kind::Zones => (format!("/zones?account.id={account}"), Some(50)),
            Kind::Workers => (format!("{a}/workers/scripts"), None),
            Kind::Pages => (format!("{a}/pages/projects"), None),
            Kind::D1 => (format!("{a}/d1/database"), Some(100)),
            Kind::R2 => (format!("{a}/r2/buckets?per_page=1000"), None),
            Kind::Kv => (format!("{a}/storage/kv/namespaces"), Some(100)),
            Kind::Queues => (format!("{a}/queues"), None),
            Kind::DurableObjects => (format!("{a}/workers/durable_objects/namespaces"), Some(100)),
            Kind::Tunnels => (format!("{a}/cfd_tunnel?is_deleted=false"), Some(100)),
        }
    }
}

pub(crate) fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

pub(crate) fn day(v: &Value, key: &str) -> String {
    text(v, key).chars().take(10).collect()
}

pub(crate) fn row(kind: Kind, v: &Value) -> Row {
    let (id, title, detail) = match kind {
        Kind::Zones => {
            let plan = v.get("plan").map(|p| text(p, "name")).unwrap_or_default();
            (text(v, "id"), text(v, "name"), [text(v, "status"), plan].join("  ·  "))
        }
        Kind::Workers => (text(v, "id"), text(v, "id"), tr!("modified {}", "sửa lần cuối {}", day(v, "modified_on"))),
        Kind::Pages => (text(v, "name"), text(v, "name"), text(v, "subdomain")),
        Kind::D1 => (text(v, "uuid"), text(v, "name"), tr!("created {}", "tạo {}", day(v, "created_at"))),
        Kind::DurableObjects => {
            let storage = if v.get("use_sqlite").and_then(Value::as_bool) == Some(true) { "SQLite" } else { "key-value" };
            (text(v, "id"), text(v, "name"), [text(v, "script"), text(v, "class"), storage.into()].join("  ·  "))
        }
        Kind::R2 => (text(v, "name"), text(v, "name"), tr!("created {}", "tạo {}", day(v, "creation_date"))),
        Kind::Kv => (text(v, "id"), text(v, "title"), text(v, "id")),
        Kind::Queues => {
            let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
            (
                text(v, "queue_id"),
                text(v, "queue_name"),
                format!("{} producer  ·  {} consumer", n("producers_total_count"), n("consumers_total_count")),
            )
        }
        Kind::Tunnels => (text(v, "id"), text(v, "name"), text(v, "status")),
    };
    let mut info = info(v);
    // The D1 list answers 0 tables for every database; only the single-item call knows.
    if kind == Kind::D1 {
        info.retain(|f| f.0 != "num_tables" && f.0 != "file_size");
    }
    Row { id, title, detail, info }
}

/// Flatten an item into (key, value) pairs: scalars, lists of scalars and one level of nesting.
pub(crate) fn info(v: &Value) -> Vec<(String, String)> {
    // Ownership and permission blobs say nothing about the resource itself.
    const SKIP: [&str; 7] = ["account", "owner", "tenant", "tenant_unit", "permissions", "meta", "settings"];
    fn scalar(v: &Value) -> Option<String> {
        match v {
            Value::String(s) => (!s.is_empty()).then(|| s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(if *b { tr!("yes", "có") } else { tr!("no", "không") }),
            Value::Array(a) => {
                let parts: Vec<String> = a
                    .iter()
                    .filter_map(|x| match x {
                        Value::String(s) => Some(s.clone()),
                        Value::Object(o) => ["name", "hostname", "script", "service", "queue_name", "colo_name"]
                            .iter()
                            .find_map(|k| o.get(*k).and_then(Value::as_str))
                            .map(str::to_string),
                        Value::Null => None,
                        other => Some(other.to_string()),
                    })
                    .collect();
                (!parts.is_empty()).then(|| parts.join(", "))
            }
            _ => None,
        }
    }
    let Some(object) = v.as_object() else { return Vec::new() };
    let mut out = Vec::new();
    for (key, value) in object.iter().filter(|(k, _)| !SKIP.contains(&k.as_str())) {
        match value {
            Value::Object(inner) => out.extend(inner.iter().filter_map(|(k, v)| scalar(v).map(|v| (format!("{key}.{k}"), v)))),
            other => out.extend(scalar(other).map(|v| (key.clone(), v))),
        }
    }
    out
}

pub struct Client {
    base: String,
    token: String,
    agent: ureq::Agent,
    /// What the statistics cover.
    pub(crate) span: Span,
}

impl Client {
    pub fn new(token: &str) -> Client {
        Client::with_base(API_BASE, token)
    }

    /// A different `base` is only used by tests.
    pub fn with_base(base: &str, token: &str) -> Client {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            // Never follow redirects, so the token cannot be sent elsewhere.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .build()
            .new_agent();
        Client { base: base.to_string(), token: token.to_string(), agent, span: Span::default() }
    }

    pub fn span(&self) -> Span {
        self.span
    }

    pub fn over(mut self, span: Span) -> Client {
        self.span = span;
        self
    }

    pub(crate) fn get(&self, path: &str) -> Result<Value, (u16, String)> {
        let res = self.agent.get(format!("{}{path}", self.base)).header("Authorization", format!("Bearer {}", self.token)).call();
        let (status, v) = read_json(res)?;
        if (200..300).contains(&status) && v.get("success").and_then(Value::as_bool) == Some(true) {
            return Ok(v);
        }
        let msg = v
            .get("errors")
            .and_then(|e| e.get(0))
            .map(|e| text(e, "message"))
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| format!("HTTP {status}"));
        Err((status, msg))
    }

    /// POST used only for read queries (GraphQL has no GET form here).
    pub(crate) fn post_query(&self, path: &str, body: &Value) -> Result<Value, String> {
        let res = self
            .agent
            .post(format!("{}{path}", self.base))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Content-Type", "application/json")
            .send(body.to_string());
        let (status, v) = read_json(res).map_err(|(_, m)| m)?;
        if (200..300).contains(&status) || v.get("errors").and_then(|e| e.get(0)).is_some() {
            Ok(v)
        } else {
            Err(tr!("Cloudflare returned HTTP {status}", "Cloudflare trả HTTP {status}"))
        }
    }

    /// Merge all pages of a list. `per_page = None` means no paging parameters.
    fn list(&self, path: &str, per_page: Option<u32>) -> Result<Vec<Value>, (u16, String)> {
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let sep = if path.contains('?') { '&' } else { '?' };
            let url = match per_page {
                Some(n) => format!("{path}{sep}page={page}&per_page={n}"),
                None if page > 1 => format!("{path}{sep}page={page}"),
                None => path.to_string(),
            };
            let v = self.get(&url)?;
            let result = v.get("result").cloned().unwrap_or(Value::Null);
            // R2 wraps its list in `result.buckets`.
            let items = result.as_array().or_else(|| result.get("buckets").and_then(Value::as_array));
            let items = items.cloned().unwrap_or_default();
            let got = items.len();
            out.extend(items);
            let info = v.get("result_info");
            let total_pages = info.and_then(|i| i.get("total_pages")).and_then(Value::as_u64);
            let more = match (total_pages, per_page) {
                (Some(t), _) => page < t,
                (None, Some(n)) => got == n as usize,
                (None, None) => false,
            };
            if !more || got == 0 {
                break;
            }
        }
        Ok(out)
    }

    pub fn accounts(&self) -> Result<Vec<Account>, String> {
        let items = self.list("/accounts", Some(50)).map_err(|(status, m)| match status {
            400 | 401 | 403 => tr!("Invalid, expired or under-privileged token ({m})", "Token không hợp lệ, đã hết hạn hoặc thiếu quyền ({m})"),
            _ => m,
        })?;
        Ok(items.iter().map(|v| Account { id: text(v, "id"), name: text(v, "name") }).collect())
    }

    pub fn section(&self, account: &str, kind: Kind) -> Section {
        let rows = (|| {
            check_id(account)?;
            let (path, per_page) = kind.path(account);
            let items = self.list(&path, per_page).map_err(|(status, m)| match status {
                401 | 403 => tr!("The token lacks the permission {}", "Token thiếu quyền {}", kind.permission()),
                _ => m,
            })?;
            let mut rows: Vec<Row> = items.iter().map(|v| row(kind, v)).collect();
            rows.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
            Ok(rows)
        })();
        Section { kind, rows }
    }

    /// More fields about one resource than its list entry has. Empty when there is no single-item call.
    pub fn item(&self, account: &str, kind: Kind, id: &str) -> Result<Vec<(String, String)>, String> {
        check_id(account)?;
        let path = match kind {
            Kind::D1 => format!("/accounts/{account}/d1/database/{}", checked(id)?),
            Kind::R2 => format!("/accounts/{account}/r2/buckets/{}", checked(id)?),
            _ => return Ok(Vec::new()),
        };
        let v = self.get(&path).map_err(|(_, m)| m)?;
        Ok(info(v.get("result").unwrap_or(&Value::Null)))
    }

    /// DNS records of one zone.
    pub fn dns_records(&self, zone: &str) -> Result<Vec<Row>, String> {
        check_id(zone)?;
        let items = self.list(&format!("/zones/{zone}/dns_records"), Some(100)).map_err(|(status, m)| match status {
            401 | 403 => tr!("The token lacks the permission Zone → DNS → Read", "Token thiếu quyền Zone → DNS → Read"),
            _ => m,
        })?;
        Ok(items.iter().map(dns_row).collect())
    }
}

/// Cloudflare has nothing to answer with here, however often it is asked: the dataset or the
/// command does not exist for this way of connecting.
pub fn unsupported(error: &str) -> bool {
    ["unable to evaluate your query", "use dataset introspection", "Unknown command", "Unknown argument"].iter().any(|m| error.contains(m))
}

/// The login is not allowed to read this.
pub fn denied(error: &str) -> bool {
    ["lacks the permission", "thiếu quyền", "Authentication error", "not authorized", "Forbidden", "status code: 403", "Status code: 403"].iter().any(|m| error.contains(m))
}

/// A resource id or name that is safe to put in a URL path or a SQL string.
pub(crate) fn checked(id: &str) -> Result<&str, String> {
    let ok = !id.is_empty() && !id.contains("..") && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    ok.then_some(id).ok_or_else(|| tr!("invalid ID", "ID không hợp lệ"))
}

pub(crate) fn dns_row(v: &Value) -> Row {
    let proxied = v.get("proxied").and_then(Value::as_bool) == Some(true);
    Row {
        id: text(v, "id"),
        title: format!("{}  {}", text(v, "type"), text(v, "name")),
        detail: format!("{}{}", text(v, "content"), if proxied { "  ·  proxied" } else { "" }),
        info: Vec::new(),
    }
}

fn read_json(res: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<(u16, Value), (u16, String)> {
    let mut res = res.map_err(|e| (0, tr!("could not reach Cloudflare: {e}", "không gọi được Cloudflare: {e}")))?;
    let status = res.status().as_u16();
    let body = res.body_mut().read_to_string().map_err(|e| (status, tr!("could not read the response: {e}", "không đọc được phản hồi: {e}")))?;
    let v = serde_json::from_str(&body).map_err(|_| (status, tr!("Cloudflare returned HTTP {status}", "Cloudflare trả HTTP {status}")))?;
    Ok((status, v))
}

pub(crate) fn check_id(id: &str) -> Result<(), String> {
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Ok(())
    } else {
        Err(tr!("invalid ID", "ID không hợp lệ"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    /// Fake HTTP server on 127.0.0.1; `route(path)` returns (status, body). Records request line and Authorization.
    fn server(route: fn(&str) -> (u16, String)) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (mut first, mut line, mut auth) = (String::new(), String::new(), String::new());
                r.read_line(&mut first).unwrap();
                let mut body_len = 0u64;
                while r.read_line(&mut line).unwrap() > 2 {
                    if line.to_lowercase().starts_with("authorization:") {
                        auth = line.trim().to_string();
                    }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        body_len = n.trim().parse().unwrap_or(0);
                    }
                    line.clear();
                }
                // An unread POST body would reset the connection when it closes.
                std::io::copy(&mut r.by_ref().take(body_len), &mut std::io::sink()).unwrap();
                let path = first.split(' ').nth(1).unwrap().to_string();
                log.lock().unwrap().push(format!("{} | {auth}", first.trim()));
                let (status, body) = route(&path);
                let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        (base, seen)
    }

    fn ok(result: &str) -> (u16, String) {
        (200, format!(r#"{{"success":true,"errors":[],"result":{result}}}"#))
    }

    #[test]
    fn lists_only_with_get_and_bearer_token() {
        let (base, seen) = server(|p| {
            if p.starts_with("/accounts?") {
                ok(r#"[{"id":"acc1","name":"Me"}]"#)
            } else {
                ok(r#"[{"id":"b-worker","modified_on":"2026-12-04T10:00:00Z"},{"id":"a-worker"}]"#)
            }
        });
        let c = Client::with_base(&base, "tok_123");
        assert_eq!(c.accounts().unwrap(), [Account { id: "acc1".into(), name: "Me".into() }]);
        let rows = c.section("acc1", Kind::Workers).rows.unwrap();
        assert_eq!(rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["a-worker", "b-worker"]);
        assert_eq!(rows[1].detail, "modified 2026-12-04");
        let log = seen.lock().unwrap();
        assert!(log.iter().all(|l| l.starts_with("GET ") && l.to_lowercase().ends_with("authorization: bearer tok_123")), "{log:?}");
    }

    #[test]
    fn follows_pages_and_reads_r2_wrapper_and_queue_counts() {
        let (base, _) = server(|p| {
            if p.contains("/storage/kv/") {
                let page = if p.contains("page=1&") { 1 } else { 2 };
                (200, format!(r#"{{"success":true,"result":[{{"id":"id{page}","title":"kv{page}"}}],"result_info":{{"total_pages":2}}}}"#))
            } else if p.contains("/r2/") {
                ok(r#"{"buckets":[{"name":"files","creation_date":"2026-01-02T00:00:00Z"}]}"#)
            } else {
                ok(r#"[{"queue_id":"q","queue_name":"jobs","producers_total_count":1,"consumers_total_count":2}]"#)
            }
        });
        let c = Client::with_base(&base, "t");
        assert_eq!(c.section("a", Kind::Kv).rows.unwrap().len(), 2);
        assert_eq!(c.section("a", Kind::R2).rows.unwrap()[0].title, "files");
        assert_eq!(c.section("a", Kind::Queues).rows.unwrap()[0].detail, "1 producer  ·  2 consumer");
    }

    #[test]
    fn errors_are_readable_and_never_contain_the_token() {
        let (base, _) = server(|p| {
            let body = r#"{"success":false,"errors":[{"code":10000,"message":"Authentication error"}]}"#.to_string();
            if p.contains("/d1/") {
                (403, body)
            } else if p.starts_with("/accounts?") {
                (401, body)
            } else {
                (500, "<html>".to_string())
            }
        });
        let c = Client::with_base(&base, "secret_token_value");
        let e = c.section("a", Kind::D1).rows.unwrap_err();
        assert!(e.contains("Account → D1 → Read"), "{e}");
        let e2 = c.accounts().unwrap_err();
        assert!(e2.contains("Invalid, expired"), "{e2}");
        let e3 = c.section("a", Kind::Workers).rows.unwrap_err();
        assert!(e3.contains("500"), "{e3}");
        assert!(![e, e2, e3].iter().any(|m| m.contains("secret_token_value")));
    }

    #[test]
    fn bad_ids_never_reach_the_network_and_dns_is_formatted() {
        let (base, seen) = server(|_| ok(r#"[{"id":"r","type":"A","name":"a.example.com","content":"1.2.3.4","proxied":true}]"#));
        let c = Client::with_base(&base, "t");
        assert!(c.section("../user", Kind::D1).rows.is_err());
        assert!(c.dns_records("x/../y").is_err());
        assert!(seen.lock().unwrap().is_empty());
        let r = c.dns_records("zone1").unwrap();
        assert_eq!((r[0].title.as_str(), r[0].detail.as_str()), ("A  a.example.com", "1.2.3.4  ·  proxied"));
    }

    /// What a Wrangler or token login reads: REST for the plan, GraphQL for usage.
    #[test]
    fn plan_and_usage_work_without_cf() {
        let (base, seen) = server(|p| {
            if p.contains("/subscriptions") {
                ok(r#"[{"rate_plan":{"public_name":"Workers Paid"},"current_period_start":"2026-01-02T00:00:00Z"}]"#)
            } else {
                // Every dataset answers the same rows; each reader takes the fields it asked for.
                let row = |id: &str| format!(r#"{{"dimensions":{{"date":"2000-01-01","databaseId":"{id}","actionType":"read"}},"sum":{{"requests":5,"cpuTimeUs":3000,"rowsRead":7,"rowsWritten":2,"readQueries":1,"writeQueries":1}}}}"#);
                (200, format!(r#"{{"data":{{"viewer":{{"accounts":[{{"rows":[{},{}]}}]}}}}}}"#, row("db1"), row("other")))
            }
        });
        let c = Client::with_base(&base, "t");
        let plan = c.plan_usage("a1").unwrap();
        assert_eq!((plan.plan, plan.since.as_str(), plan.errors.len()), (crate::Plan::Paid, "2026-01-02", 0));
        let used = |l| plan.quotas.iter().find(|q| q.limit == l).map(|q| q.used);
        assert_eq!(used(crate::Limit::WorkerRequests), Some(10));
        assert_eq!(used(crate::Limit::WorkerCpuMs), Some(6));
        assert_eq!(used(crate::Limit::D1RowsRead), Some(14));
        assert_eq!(used(crate::Limit::KvReads), Some(10));
        assert_eq!(used(crate::Limit::KvWrites), Some(0));
        let u = c.usage("a1", Kind::D1, "db1").unwrap();
        assert_eq!(u.series.len(), 3);
        assert!(c.usage("a1", Kind::D1, "x'} ").is_err());
        assert!(seen.lock().unwrap().iter().any(|l| l.starts_with("POST /graphql")));
    }

    #[test]
    fn top_queries_and_worker_health_over_graphql() {
        let (base, _) = server(|_| {
            let row = r#"{"count":4,"sum":{"rowsRead":200,"rowsWritten":1,"requests":7},"avg":{"queryDurationMs":0.5},"quantiles":{"cpuTimeP50":2000,"cpuTimeP99":9000},"dimensions":{"query":"SELECT 1","status":"success"}}"#;
            (200, format!(r#"{{"data":{{"viewer":{{"accounts":[{{"rows":[{row}]}}]}}}}}}"#))
        });
        let c = Client::with_base(&base, "t");
        let q = c.d1_queries("a1", "db1").unwrap();
        assert_eq!((q[0].sql.as_str(), q[0].calls, q[0].rows_read, q[0].rows_written), ("SELECT 1", 4, 200, 1));
        let h = c.worker_health("a1", "api").unwrap();
        assert_eq!((h.outcomes, h.cpu_us), (vec![("success".to_string(), 7)], Some((2000, 9000))));
    }

    #[test]
    fn token_shape() {
        assert!(crate::valid_token(&"a1_-".repeat(10)));
        for bad in ["", "short", "has space in the middle of it", "line\nbreak_aaaaaaaaaaaaaaaa"] {
            assert!(!crate::valid_token(bad), "{bad:?}");
        }
    }
}

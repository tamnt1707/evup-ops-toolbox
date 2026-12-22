//! Worker logs, cut down to what helps find a bug. Requests carry headers, locations and
//! query strings, so only the fields named here are kept, and secrets are masked in all text.
use crate::client::{check_id, checked};
use crate::{Cf, Client};
use ops_core::tr;
use regex::{Captures, Regex};
use serde_json::{json, Map, Value};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_LOG_HOURS: u32 = 168;
pub const MAX_LOG_EVENTS: u32 = 100;
/// Longest text kept in one field; stacks are the long ones.
const MAX_TEXT: usize = 4000;

#[derive(Debug, Clone, Default)]
pub struct LogQuery {
    /// One Worker; all of them when absent.
    pub worker: Option<String>,
    /// How far back to look.
    pub hours: u32,
    /// Only errors, exceptions and resource limits.
    pub errors_only: bool,
    /// Text the event has to contain.
    pub search: Option<String>,
    pub limit: u32,
}

fn filter(key: &str, value: &str) -> Value {
    json!({ "kind": "filter", "key": key, "operation": "eq", "type": "string", "value": value })
}

fn body(q: &LogQuery, now_ms: u64) -> Result<Value, String> {
    let hours = u64::from(q.hours.clamp(1, MAX_LOG_HOURS));
    let mut filters = Vec::new();
    if let Some(w) = &q.worker {
        filters.push(filter("$metadata.service", checked(w)?));
    }
    if q.errors_only {
        // A client that hangs up also ends a request without "ok", and is not an error.
        let mut any = vec![filter("$metadata.level", "error")];
        any.extend(["exception", "exceededCpu", "exceededMemory"].map(|o| filter("$workers.outcome", o)));
        filters.push(json!({ "kind": "group", "filterCombination": "or", "filters": any }));
    }
    let mut parameters = json!({ "filters": filters, "filterCombination": "and" });
    if let Some(text) = q.search.as_deref().filter(|s| !s.is_empty()) {
        parameters["needle"] = json!({ "value": text, "matchCase": false });
    }
    // `dry` runs the query without saving it to the account.
    Ok(json!({
        "queryId": "ops-toolbox",
        "dry": true,
        "view": "events",
        "limit": q.limit.clamp(1, MAX_LOG_EVENTS),
        "timeframe": { "from": now_ms.saturating_sub(hours * 3_600_000), "to": now_ms },
        "parameters": parameters,
    }))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| u64::try_from(d.as_millis()).unwrap_or(0)).unwrap_or(0)
}

static SECRETS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (r"eyJ[\w-]+\.[\w-]+\.[\w-]+", "[token]"),
        (r"(?i)\b(bearer|basic)\s+[\w.+/=-]{8,}", "$1 [token]"),
        (r"[\w.+-]+@[\w-]+\.[\w.-]+", "[email]"),
        // A query string or fragment of a URL.
        (r"([/\w.-])[?#][\w%.~+-]+=[^\s'\x22)\]]*", "$1?[query]"),
        (r"(?i)((?:password|passwd|secret|token|api[_-]?key|authorization|cookie|signature|otp)[\w-]*[\x22']?\s*[:=]\s*[\x22']?)[^\s\x22',;&}\[]+", "$1[hidden]"),
        (r"\b(?:\d{1,3}\.){3}\d{1,3}\b", "[ip]"),
    ]
    .into_iter()
    .map(|(pattern, with)| (Regex::new(pattern).expect("pattern"), with))
    .collect()
});

static LONG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_+=]{32,}").expect("pattern"));

/// Mask what looks like a secret or says who someone is.
pub fn redact(text: &str) -> String {
    let mut out = text.to_string();
    for (pattern, with) in SECRETS.iter() {
        out = pattern.replace_all(&out, *with).into_owned();
    }
    // Long runs mixing letters and digits are keys or ids; long words are not.
    out = LONG
        .replace_all(&out, |c: &Captures| {
            let run = &c[0];
            let random = run.bytes().any(|b| b.is_ascii_digit()) && run.bytes().any(|b| b.is_ascii_alphabetic());
            if random { "[token]".to_string() } else { run.to_string() }
        })
        .into_owned();
    match out.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &out[..end]),
        None => out,
    }
}

/// Redact every string, and hide values filed under a telling name.
fn clean(key: &str, v: &Value) -> Value {
    let k = key.to_ascii_lowercase();
    if ["password", "secret", "token", "authorization", "cookie", "apikey", "api_key", "api-key"].iter().any(|s| k.contains(s)) {
        return json!("[hidden]");
    }
    match v {
        Value::String(s) => json!(redact(s)),
        Value::Array(a) => Value::Array(a.iter().take(20).map(|x| clean(key, x)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), clean(k, x))).collect()),
        other => other.clone(),
    }
}

/// One event as the fields worth reading; absent ones are left out.
fn event(raw: &Value) -> Value {
    let meta = &raw["$metadata"];
    let worker = &raw["$workers"];
    let at = &worker["event"];
    let exception = &raw["source"]["exception"];
    let mut out = Map::new();
    let mut put = |name: &str, v: &Value| {
        if !v.is_null() && v != "" {
            out.insert(name.to_string(), clean(name, v));
        }
    };
    put("time_ms", &raw["timestamp"]);
    put("worker", &meta["service"]);
    put("level", &meta["level"]);
    put("outcome", &worker["outcome"]);
    put("event", &worker["eventType"]);
    put("method", &at["request"]["method"]);
    put("path", &at["request"]["path"]);
    put("status", &at["response"]["status"]);
    put("cron", &at["cron"]);
    put("cpu_ms", &worker["cpuTimeMs"]);
    put("wall_ms", &worker["wallTimeMs"]);
    put("version", &worker["scriptVersion"]["id"]);
    put("message", &meta["message"]);
    put("error", &meta["error"]);
    put("exception", &exception["name"]);
    put("stack", &exception["stack"]);
    // What the Worker itself logged as fields.
    if let Some(mut own) = raw["source"].as_object().cloned() {
        ["exception", "message", "level"].iter().for_each(|k| {
            own.remove(*k);
        });
        if !own.is_empty() {
            put("fields", &Value::Object(own));
        }
    }
    Value::Object(out)
}

const ATTEMPTS: u32 = 3;

/// Cloudflare gives up on a wide log search after a few seconds, and often answers the next try.
fn patient(mut ask: impl FnMut() -> Result<Value, String>) -> Result<Value, String> {
    let timed_out = |e: &str| e.contains("504") || e.contains("GatewayTimeout");
    let mut last = ask();
    for _ in 1..ATTEMPTS {
        match &last {
            Err(e) if timed_out(e) => last = ask(),
            _ => break,
        }
    }
    last.map_err(|e| match timed_out(&e) {
        true => tr!("Cloudflare timed out reading the logs. Ask for fewer hours or one Worker", "Cloudflare hết thời gian khi đọc log. Hãy chọn ít giờ hơn hoặc một Worker"),
        false => e,
    })
}

/// `answer` is the query result: `{events: {events: [...]}}`.
fn events(answer: &Value) -> Vec<Value> {
    answer["events"]["events"].as_array().into_iter().flatten().map(event).collect()
}

impl Client {
    pub fn logs(&self, account: &str, q: &LogQuery) -> Result<Vec<Value>, String> {
        check_id(account)?;
        let (path, body) = (format!("/accounts/{account}/workers/observability/telemetry/query"), body(q, now_ms())?);
        let v = patient(|| self.post_query(&path, &body))?;
        if v["success"] != true {
            let why = v["errors"][0]["message"].as_str().unwrap_or("?");
            return Err(tr!("Logs could not be read: {why}. Connect with cf, or an API token that has Account → Workers Observability → Read (Wrangler's login is not allowed to)", "Không đọc được log: {why}. Hãy kết nối bằng cf, hoặc API token có quyền Account → Workers Observability → Read (đăng nhập Wrangler không được phép)"));
        }
        Ok(events(&v["result"]))
    }
}

impl Cf {
    pub fn logs(&self, account: &str, q: &LogQuery) -> Result<Vec<Value>, String> {
        check_id(account)?;
        let body = body(q, now_ms())?.to_string();
        Ok(events(&patient(|| self.json(account, &["observability", "telemetry", "query", "--body", &body]))?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_secrets_but_keeps_the_error_readable() {
        let text = "Failed for jane@example.com from 203.0.113.9: GET /reset?code=123456 Authorization: Bearer abcdef123456 \
                    password=hunter2 key zz_fake_51Habcdefghij0123456789abcdefghij jwt eyJa.eyJb.c2ln at handleRequest (index.js:10:5)";
        let out = redact(text);
        for secret in ["jane@", "203.0.113.9", "123456", "abcdef123456", "hunter2", "51Habcdef", "eyJa"] {
            assert!(!out.contains(secret), "{secret} left in: {out}");
        }
        assert!(out.contains("Failed for [email]") && out.contains("at handleRequest (index.js:10:5)"), "{out}");
        assert_eq!(redact("TypeError: x is not a function in veryLongFunctionNameThatOnlyHasLetters"), "TypeError: x is not a function in veryLongFunctionNameThatOnlyHasLetters");
    }

    #[test]
    fn a_timeout_is_tried_again_and_explained() {
        let mut calls = 0;
        let ok = patient(|| {
            calls += 1;
            if calls < 3 { Err("Status code: 504".into()) } else { Ok(json!(1)) }
        });
        assert_eq!((ok, calls), (Ok(json!(1)), 3));
        calls = 0;
        let failed = patient(|| {
            calls += 1;
            Err("GatewayTimeoutError <html>".into())
        });
        assert!(calls == 3 && !failed.unwrap_err().contains("<html>"));
        assert_eq!(patient(|| Err("no access".into())), Err("no access".to_string()));
    }

    #[test]
    fn keeps_only_the_listed_fields() {
        let raw = json!({
            "timestamp": 1,
            "$metadata": {"service": "api", "level": "error", "error": "boom", "account": "acc"},
            "$workers": {"outcome": "exception", "event": {"request": {"method": "GET", "path": "/a", "url": "https://x/a?t=1", "headers": {"cookie": "c"}, "cf": {"city": "Town"}}}},
            "source": {"level": "error", "userToken": "abc", "exception": {"name": "Error", "stack": "at f"}}
        });
        let e = event(&raw);
        let text = e.to_string();
        assert!(!text.contains("Town") && !text.contains("https://") && !text.contains("cookie") && !text.contains("acc\""), "{text}");
        assert_eq!((e["path"].as_str(), e["stack"].as_str(), e["fields"]["userToken"].as_str()), (Some("/a"), Some("at f"), Some("[hidden]")));
    }

    #[test]
    fn the_query_is_not_saved_and_stays_within_limits() {
        let q = LogQuery { worker: Some("api".into()), hours: 9999, errors_only: true, search: None, limit: 9999 };
        let b = body(&q, 1_000_000_000_000).unwrap();
        assert_eq!((b["dry"].as_bool(), b["limit"].as_u64(), b["timeframe"]["from"].as_u64()), (Some(true), Some(100), Some(1_000_000_000_000 - 168 * 3_600_000)));
        assert_eq!(b["parameters"]["filters"].as_array().unwrap().len(), 2);
        assert!(body(&LogQuery { worker: Some("a b".into()), ..q }, 0).is_err());
    }
}

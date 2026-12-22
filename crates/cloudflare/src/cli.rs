//! Using the login of a Cloudflare command line tool instead of an API token.
//!
//! - Wrangler hands out its token (`wrangler auth token`), so the REST client is used as usual.
//! - `cf` keeps its credentials to itself, so resources are listed by running its `list` commands.
use crate::Span;
use crate::client::{check_id, checked, day, dns_row, info, row, text, Account, Kind, Row, Section};
use ops_core::{run_with, tr, CmdOutput, OnLine};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

pub(crate) const LIST_TIMEOUT: Duration = Duration::from_secs(60);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_PAGES: u64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Wrangler,
    Cf,
}

impl Tool {
    /// Program name, which is also the npm package name.
    pub fn name(self) -> &'static str {
        match self {
            Tool::Wrangler => "wrangler",
            Tool::Cf => "cf",
        }
    }

    pub fn from_name(name: &str) -> Option<Tool> {
        [Tool::Wrangler, Tool::Cf].into_iter().find(|t| t.name() == name)
    }
}

/// PATH of the user's login shell (nvm and friends add to it), joined with the usual tool directories.
/// Apps launched from Finder only get a minimal PATH.
pub fn login_shell_path() -> String {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/bash" }.into());
    let script = "printf '__OPS_PATH__%s__OPS_END__' \"$PATH\"";
    let own = ops_core::run_cmd(&shell, &["-ilc", script], Duration::from_secs(5))
        .ok()
        .and_then(|o| between(&o.stdout, "__OPS_PATH__", "__OPS_END__"));
    match own {
        Some(p) => format!("{p}:{}", ops_core::tool_path()),
        None => ops_core::tool_path(),
    }
}

fn between(s: &str, start: &str, end: &str) -> Option<String> {
    let a = s.find(start)? + start.len();
    let b = s[a..].find(end)? + a;
    Some(s[a..b].to_string())
}

/// Where programs are searched and run.
#[derive(Debug, Clone)]
pub struct Shell {
    pub path: String,
    /// Neutral working directory: `cf` and Wrangler read config and `.env` files from the current one.
    pub cwd: PathBuf,
}

impl Shell {
    pub fn find(&self, program: &str) -> Option<String> {
        let found = ops_core::resolve_bin_in(program, &[], Some(&self.path));
        found.contains('/').then_some(found)
    }

    pub(crate) fn run(&self, bin: &str, args: &[&str], timeout: Duration, account: Option<&str>, on_line: Option<OnLine>) -> Result<CmdOutput, String> {
        let mut envs = vec![("PATH", self.path.as_str())];
        if let Some(a) = account {
            envs.push(("CLOUDFLARE_ACCOUNT_ID", a));
        }
        run_with(bin, args, timeout, &envs, Some(&self.cwd), on_line).map_err(|e| e.to_string())
    }

    /// The token Wrangler is logged in with (it refreshes an expired one itself).
    pub fn wrangler_token(&self, bin: &str) -> Result<String, String> {
        let out = self.run(bin, &["auth", "token", "--json"], LIST_TIMEOUT, None, None)?;
        let token = json_in(&out.stdout).map(|v| text(&v, "token")).filter(|t| !t.is_empty());
        // Never echo stdout in the error: it can hold the token.
        token.filter(|_| out.status_ok).ok_or_else(|| {
            tr!("Wrangler is not logged in (or too old for `wrangler auth token`): {}", "Wrangler chưa đăng nhập (hoặc bản quá cũ, không có `wrangler auth token`): {}", last_line(&out.stderr))
        })
    }

    /// Accounts of the `cf` login, or an error when it is not logged in.
    pub fn cf_accounts(&self, bin: &str) -> Result<Vec<Account>, String> {
        // No `--json`: cf prints JSON when not attached to a terminal, and older releases reject the flag.
        let out = self.run(bin, &["auth", "whoami"], LIST_TIMEOUT, None, None)?;
        let v = json_in(&out.stdout).unwrap_or(Value::Null);
        if v.get("authenticated").and_then(Value::as_bool) != Some(true) || v.get("tokenValid").and_then(Value::as_bool) == Some(false) {
            return Err(tr!("cf is not logged in", "cf chưa đăng nhập"));
        }
        let accounts = v.get("accounts").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(accounts.iter().map(|a| Account { id: text(a, "id"), name: text(a, "name") }).collect())
    }

    /// Opens the browser; `on_line` receives the tool's output (link, one-time code).
    pub fn login(&self, tool: Tool, bin: &str, on_line: OnLine) -> Result<(), String> {
        let args: &[&str] = match tool {
            Tool::Wrangler => &["login"],
            Tool::Cf => &["auth", "login"],
        };
        let out = self.run(bin, args, LOGIN_TIMEOUT, None, Some(on_line))?;
        if out.status_ok {
            Ok(())
        } else {
            Err(tr!("Login failed: {}", "Đăng nhập thất bại: {}", last_line(&out.stderr)))
        }
    }

    pub fn install(&self, tool: Tool, on_line: OnLine) -> Result<(), String> {
        let npm = self.find("npm").ok_or_else(|| {
            tr!("npm was not found. Install Node.js first (nodejs.org)", "Không tìm thấy npm. Hãy cài Node.js trước (nodejs.org)")
        })?;
        let out = self.run(&npm, &["install", "--global", tool.name()], INSTALL_TIMEOUT, None, Some(on_line))?;
        if out.status_ok {
            Ok(())
        } else {
            Err(tr!("Install failed: {}", "Cài đặt thất bại: {}", last_line(&out.stderr)))
        }
    }
}

/// The JSON value in a tool's stdout, skipping any banner printed before it.
pub(crate) fn json_in(out: &str) -> Option<Value> {
    let start = out.find(['{', '['])?;
    serde_json::Deserializer::from_str(&out[start..]).into_iter::<Value>().next()?.ok()
}

/// The error message in stderr: `cf` draws a box, or puts a JSON record on the last line.
pub(crate) fn last_line(stderr: &str) -> String {
    let boxed: Vec<&str> = stderr.lines().filter_map(|l| l.trim().strip_prefix('│')).map(str::trim).filter(|l| !l.is_empty()).collect();
    if !boxed.is_empty() {
        return boxed.join(" ").chars().take(200).collect();
    }
    let line = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let message = json_in(line).and_then(|v| {
        [v.pointer("/error/message"), v.get("message"), v.get("error")].into_iter().flatten().find_map(|m| m.as_str().map(str::to_string))
    });
    message.unwrap_or_else(|| line.to_string()).chars().take(200).collect()
}

/// `result_info: {...}` on stderr tells how many pages there are.
fn total_pages(stderr: &str) -> Option<u64> {
    let line = stderr.lines().find_map(|l| l.trim().strip_prefix("result_info:"))?;
    json_in(line)?.get("total_pages")?.as_u64()
}

/// `cf` run for one account.
#[derive(Debug, Clone)]
pub struct Cf {
    pub shell: Shell,
    pub bin: String,
    /// What the statistics cover.
    pub span: Span,
}

impl Cf {
    fn list(&self, args: &[&str], per_page: u64, account: Option<&str>) -> Result<Vec<Value>, String> {
        let mut all = Vec::new();
        let size = per_page.to_string();
        // Which list commands take `--per-page` differs between releases.
        let mut paged = true;
        for page in 1..=MAX_PAGES {
            let number = page.to_string();
            let mut full = args.to_vec();
            if paged {
                full.extend(["--per-page", size.as_str()]);
            }
            if page > 1 {
                full.extend(["--page", number.as_str()]);
            }
            let mut out = self.shell.run(&self.bin, &full, LIST_TIMEOUT, account, None)?;
            if !out.status_ok && paged && out.stderr.contains("Unknown argument") {
                paged = false;
                out = self.shell.run(&self.bin, args, LIST_TIMEOUT, account, None)?;
            }
            if !out.status_ok {
                return Err(last_line(&out.stderr));
            }
            let v = json_in(&out.stdout).ok_or_else(|| tr!("cf did not return JSON", "cf không trả về JSON"))?;
            // Lists are bare arrays; R2 may wrap its own in `buckets`.
            let items = v.as_array().or_else(|| v.get("buckets").and_then(Value::as_array)).or_else(|| v.get("result").and_then(Value::as_array));
            let items = items.cloned().unwrap_or_default();
            let got = items.len() as u64;
            all.extend(items);
            let more = paged && total_pages(&out.stderr).map_or(got == per_page, |t| page < t);
            // R2 pages by cursor, not by number: one large page is all we ask for.
            if !more || got == 0 || args.first() == Some(&"r2") {
                break;
            }
        }
        Ok(all)
    }

    /// Rows of one `cf analytics sql` query (read-only: the endpoint only runs SELECTs).
    /// `zone` narrows the scope to one domain; the endpoint refuses a `zoneTag` condition in the SQL itself.
    pub(crate) fn query(&self, account: &str, zone: Option<&str>, sql: &str, from: &str, to: &str) -> Result<Vec<Value>, String> {
        let (scope, tag) = zone.map_or(("--scope-account-tag", account), |z| ("--scope-zone-tag", z));
        let sql = self.span.sql(sql);
        let args = ["analytics", "sql", "post", scope, tag, "--time-range-start", from, "--time-range-end", to, "--query", &sql];
        let out = self.shell.run(&self.bin, &args, LIST_TIMEOUT, Some(account), None)?;
        if !out.status_ok {
            return Err(last_line(&out.stderr));
        }
        let rows = json_in(&out.stdout).and_then(|v| v.get("data").and_then(Value::as_array).cloned());
        let rows = rows.map(|mut rows| {
            rows.iter_mut().for_each(|r| self.span.relabel(r, "day"));
            rows
        });
        rows.ok_or_else(|| tr!("cf did not return JSON", "cf không trả về JSON"))
    }

    pub fn section(&self, account: &str, kind: Kind) -> Section {
        let rows = (|| {
            check_id(account)?;
            let (args, per_page): (Vec<&str>, u64) = match kind {
                Kind::Zones => (vec!["zones", "list", "--account-id", account], 50),
                Kind::Workers => (vec!["workers", "list"], 100),
                Kind::Pages => (vec!["pages", "projects", "list"], 10),
                Kind::D1 => (vec!["d1", "list"], 100),
                Kind::R2 => (vec!["r2", "buckets", "list"], 1000),
                Kind::Kv => (vec!["kv", "namespaces", "list"], 100),
                Kind::Queues => (vec!["queues", "list"], 100),
                Kind::DurableObjects => (vec!["durable-objects", "namespaces", "list"], 100),
                Kind::Tunnels => (vec!["tunnels", "list"], 100),
            };
            let mut listed = self.list(&args, per_page, Some(account));
            // Newer releases shorten `pages projects list` to `pages list`.
            if kind == Kind::Pages && listed.as_ref().is_err_and(|e| e.starts_with("Unknown command")) {
                listed = self.list(&["pages", "list"], per_page, Some(account));
            }
            let items = listed?;
            let mut rows: Vec<Row> = items
                .iter()
                .map(|v| {
                    let mut r = row(kind, v);
                    // cf lists Workers (with a name) rather than scripts (whose id is the name).
                    if kind == Kind::Workers && !text(v, "name").is_empty() {
                        r.title = text(v, "name");
                        r.detail = tr!("modified {}", "sửa lần cuối {}", day(v, "updated_on"));
                    }
                    r
                })
                .collect();
            rows.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
            Ok(rows)
        })();
        Section { kind, rows }
    }

    /// More fields about one resource than its list entry has.
    pub fn item(&self, account: &str, kind: Kind, id: &str) -> Result<Vec<(String, String)>, String> {
        check_id(account)?;
        let args: Vec<&str> = match kind {
            Kind::D1 => vec!["d1", "get", checked(id)?],
            Kind::R2 => vec!["r2", "buckets", "get", checked(id)?],
            _ => return Ok(Vec::new()),
        };
        let out = self.shell.run(&self.bin, &args, LIST_TIMEOUT, Some(account), None)?;
        if !out.status_ok {
            return Err(last_line(&out.stderr));
        }
        Ok(info(&json_in(&out.stdout).ok_or_else(|| tr!("cf did not return JSON", "cf không trả về JSON"))?))
    }

    /// One command's JSON answer.
    pub(crate) fn json(&self, account: &str, args: &[&str]) -> Result<Value, String> {
        let out = self.shell.run(&self.bin, args, LIST_TIMEOUT, Some(account), None)?;
        if !out.status_ok {
            return Err(last_line(&out.stderr));
        }
        json_in(&out.stdout).ok_or_else(|| tr!("cf did not return JSON", "cf không trả về JSON"))
    }

    pub fn dns_records(&self, zone: &str) -> Result<Vec<Row>, String> {
        check_id(zone)?;
        Ok(self.list(&["dns", "records", "list", "--zone", zone], 100, None)?.iter().map(dns_row).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A shell whose PATH holds one fake program.
    fn fake(name: &str, script: &str) -> (tempfile::TempDir, Shell, String) {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join(name);
        std::fs::write(&bin, format!("#!/bin/sh\n{script}")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shell = Shell { path: format!("{}:/usr/bin:/bin", d.path().display()), cwd: d.path().into() };
        let found = shell.find(name).unwrap();
        (d, shell, found)
    }

    #[test]
    fn reads_the_wrangler_token_past_a_banner_and_never_leaks_it_on_failure() {
        let (_d, s, bin) = fake("wrangler", "echo ' wrangler 4'\necho '{\"type\":\"oauth\",\"token\":\"tok_1\"}'");
        assert_eq!(s.wrangler_token(&bin).unwrap(), "tok_1");
        let (_d, s, bin) = fake("wrangler", "echo '{\"token\":\"tok_secret\"}'\necho 'not logged in' >&2\nexit 1");
        let e = s.wrangler_token(&bin).unwrap_err();
        assert!(e.contains("not logged in") && !e.contains("tok_secret"), "{e}");
        assert!(s.find("nope").is_none());
    }

    #[test]
    fn cf_lists_all_pages_for_the_chosen_account() {
        let script = r#"
case "$*" in
  "auth whoami") echo '{"authenticated":true,"tokenValid":true,"accounts":[{"id":"a1","name":"Me"}]}';;
  "workers list --per-page 100") echo '[{"id":"x","name":"'$CLOUDFLARE_ACCOUNT_ID'-b","updated_on":"2026-12-01T00:00:00Z"}]'; echo 'result_info: {"page":1,"total_pages":2}' >&2;;
  "workers list --per-page 100 --page 2") echo '[{"id":"y","name":"a"}]'; echo 'result_info: {"page":2,"total_pages":2}' >&2;;
  *) echo 'loading' >&2; echo '{"error":{"message":"no permission"}}' >&2; exit 1;;
esac"#;
        let (_d, shell, bin) = fake("cf", script);
        assert_eq!(shell.cf_accounts(&bin).unwrap(), [Account { id: "a1".into(), name: "Me".into() }]);
        let cf = Cf { shell, bin, span: Default::default() };
        let rows = cf.section("a1", Kind::Workers).rows.unwrap();
        assert_eq!(rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["a", "a1-b"]);
        assert_eq!(rows[1].detail, "modified 2026-12-01");
        assert_eq!(cf.section("a1", Kind::D1).rows.unwrap_err(), "no permission");
        assert!(cf.dns_records("../x").is_err());
    }

    /// Behaviour recorded from cf 0.15: no `--json` flag, no paging on queues, Pages under `projects`.
    #[test]
    fn copes_with_the_commands_of_cf_0_15() {
        let script = r#"
box() { echo '  -h, --help  Show help' >&2; echo '┌ Error' >&2; echo "│ $1" >&2; echo '└' >&2; exit 1; }
case "$*" in
  "auth whoami") echo '{"authenticated":true,"accounts":[{"id":"a1","name":"Me"}]}';;
  "queues list") echo '[{"queue_id":"q1","queue_name":"jobs"}]';;
  queues*) box 'Unknown arguments: per-page, perPage';;
  "tunnels list --per-page 100") echo '[{"id":"t1","name":"office","status":"healthy"}]';;
  "pages projects list --per-page 10") echo '[{"id":"p1","name":"site"}]';;
  pages*) box 'Unknown command: list';;
  *) box 'Authentication error';;
esac"#;
        let (_d, shell, bin) = fake("cf", script);
        assert_eq!(shell.cf_accounts(&bin).unwrap().len(), 1);
        let cf = Cf { shell, bin, span: Default::default() };
        assert_eq!(cf.section("a1", Kind::Queues).rows.unwrap().len(), 1);
        assert_eq!(cf.section("a1", Kind::Tunnels).rows.unwrap()[0].detail, "healthy");
        assert_eq!(cf.section("a1", Kind::Pages).rows.unwrap().len(), 1);
        assert_eq!(cf.section("a1", Kind::D1).rows.unwrap_err(), "Authentication error");
    }

    #[test]
    fn details_of_one_resource_come_from_get_and_analytics() {
        let script = r#"
case "$*" in
  "d1 get db-1") echo '{"uuid":"db-1","file_size":2048,"read_replication":{"mode":"auto"},"account":{"id":"a1"},"jurisdiction":null}';;
  *states.kvStorage*) echo '│ 503 Service Unavailable' >&2; exit 1;;
  *"--scope-zone-tag z1"*zoneTag*) echo 'zone condition refused' >&2; exit 1;;
  *--scope-zone-tag*) echo '{"data":[]}';;
  *) echo '{"data":[]}';;
esac"#;
        let (_d, shell, bin) = fake("cf", script);
        let cf = Cf { shell, bin, span: Default::default() };
        let info = cf.item("a1", Kind::D1, "db-1").unwrap();
        let keys: Vec<&str> = info.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(keys, ["file_size", "read_replication.mode", "uuid"], "owner blobs and nulls are left out");
        assert!(cf.item("a1", Kind::Workers, "w").unwrap().is_empty(), "no single-item call");

        let zone = cf.usage("a1", Kind::Zones, "z1").unwrap();
        assert_eq!(zone.series.len(), 2);
        assert!(zone.series.iter().all(|s| s.days.len() == crate::Span::Week.labels().len()));

        // A refused storage query keeps the daily figures and says why.
        let kv = cf.usage("a1", Kind::Kv, "ns1").unwrap();
        assert_eq!(kv.series.len(), 1);
        assert!(kv.levels.is_empty() && kv.warning.contains("503"), "{kv:?}");

        for bad in ["x' OR 1=1 --", "../etc", ""] {
            assert!(cf.usage("a1", Kind::Kv, bad).is_err(), "{bad:?}");
            assert!(cf.item("a1", Kind::D1, bad).is_err(), "{bad:?}");
        }
    }

    /// The SQL API already applies the sample weights to count and sum; weighting again inflated
    /// every figure (D1 by more than ten times).
    #[test]
    fn analytics_queries_never_weight_the_samples_themselves() {
        let (d, shell, bin) = fake("cf", "case \"$*\" in analytics*) echo \"$*\" >> sql; echo '{\"data\":[]}';; *) echo '[]';; esac");
        let cf = Cf { shell, bin, span: Default::default() };
        cf.workers_stats("a1").unwrap();
        cf.traffic_stats("a1").unwrap();
        cf.storage_stats("a1").unwrap();
        cf.plan_usage("a1").unwrap();
        for kind in Kind::ALL {
            cf.usage("a1", kind, "x1").unwrap();
            cf.rankings("a1", kind).unwrap();
        }
        cf.d1_queries("a1", "x1").unwrap();
        cf.worker_health("a1", "x1").unwrap();
        let sent = std::fs::read_to_string(d.path().join("sql")).unwrap();
        assert!(sent.contains("events.d1Queries") && !sent.contains("(sampleInterval") && !sent.contains("* sampleInterval"), "{sent}");
    }

    #[test]
    fn login_reports_output_lines_as_they_come() {
        let (_d, s, bin) = fake("cf", "echo 'Code: ABCD'");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        s.login(Tool::Cf, &bin, std::sync::Arc::new(move |l: &str| sink.lock().unwrap().push(l.to_string()))).unwrap();
        assert_eq!(*seen.lock().unwrap(), ["Code: ABCD"]);
    }
}

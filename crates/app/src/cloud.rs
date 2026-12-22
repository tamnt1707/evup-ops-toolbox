//! Cloudflare page: token in the Keychain + API reads. Every function blocks; call from a background thread.
use ops_core::tr;
use ops_cloudflare::{login_shell_path, valid_token, Account, Cf, Client, Day, Kind, Row, Section, Shell, Stats, SystemStore, TokenStore, Tool, Workers, API_BASE, PlanUsage, Health, LogQuery, Query, Ranking, Binding, StatusDay, Span, SecurityEvent, Certificate, Deployment, denied, unsupported};
use ops_core::OnLine;
use crate::dashboard::{self, Chart, Meter};
use crate::records;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// Whether a failed optional part is left out of sight instead of reported. A command line login
/// cannot be given more permissions; a token can, so it is told which one.
fn hidden(auth: Auth, error: &str) -> bool {
    unsupported(error) || (matches!(auth, Auth::Cli(_)) && denied(error))
}

/// How the app authenticates to Cloudflare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    /// A read-only API token kept in the Keychain.
    Token,
    /// The login of a command line tool.
    Cli(Tool),
}

impl Auth {
    pub fn name(self) -> &'static str {
        match self {
            Auth::Token => "token",
            Auth::Cli(t) => t.name(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connect {
    Ready,
    /// The tool is not installed.
    Missing(Tool),
}

/// What one tab of the page shows: the overview (statistics only) or one service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub auth: Auth,
    pub accounts: Vec<Account>,
    pub account_id: String,
    pub tab: Option<Kind>,
    /// The service's resources; `None` on the overview.
    pub section: Option<Section>,
    /// Only the parts this tab draws are filled in; the rest stay empty.
    pub stats: Stats,
    /// Totals per resource of the open tab.
    pub rankings: Result<Vec<Ranking>, String>,
    /// Response codes, on the domain tab.
    pub status: Option<Result<Vec<StatusDay>, String>>,
    /// Requests the security rules acted on, on the domain tab.
    pub security: Option<Result<Vec<SecurityEvent>, String>>,
    /// Plan and quotas, on the overview.
    pub plan: Option<Result<PlanUsage, String>>,
}

/// What has been fetched for the current account. Failures are not kept, so they are retried.
#[derive(Default)]
struct Cache {
    account: String,
    accounts: Option<Vec<Account>>,
    sections: HashMap<Kind, Vec<Row>>,
    plan: Option<PlanUsage>,
    /// Statistics, kept per period so switching back is instant.
    spans: HashMap<Span, Figures>,
    bindings: Option<Arc<AllBindings>>,
}

#[derive(Default)]
struct Figures {
    workers: Option<Workers>,
    traffic: Option<Vec<Day>>,
    storage: Option<Vec<(String, u64)>>,
    rankings: HashMap<Kind, Vec<Ranking>>,
    status: Option<Vec<StatusDay>>,
    security: Option<Vec<SecurityEvent>>,
}

impl Cache {
    fn of(&mut self, span: Span) -> &mut Figures {
        self.spans.entry(span).or_default()
    }
}

/// (Worker, what it is bound to), for every Worker of the account.
type AllBindings = Vec<(String, Vec<Binding>)>;

/// Everything known about one resource.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    /// (label, value)
    pub fields: Vec<(String, String)>,
    pub charts: Vec<Chart>,
    /// DNS records, for a domain.
    pub records: Vec<Row>,
    /// Heaviest queries of a database.
    pub queries: Vec<Meter>,
    /// A Worker's latest deployments, newest first.
    pub deployments: Vec<Deployment>,
    /// A domain's certificates, the first to expire first.
    pub certificates: Vec<Certificate>,
    /// What a Worker uses, or which Workers use a resource: (name, detail).
    pub links: Vec<(String, String)>,
    /// Parts that could not be read.
    pub errors: Vec<String>,
}

/// Databases asked for their size at the same time.
const D1_AT_ONCE: usize = 8;

/// Workers asked for their bindings at the same time.
const WORKERS_AT_ONCE: usize = 6;

/// Where the resources come from: the REST API, or `cf` commands.
enum Source {
    Api(Client),
    Cf(Cf),
}

impl Source {
    fn section(&self, account: &str, kind: Kind) -> Section {
        match self {
            Source::Api(c) => c.section(account, kind),
            Source::Cf(c) => c.section(account, kind),
        }
    }

    fn item(&self, account: &str, kind: Kind, id: &str) -> Result<Vec<(String, String)>, String> {
        match self {
            Source::Api(c) => c.item(account, kind, id),
            Source::Cf(c) => c.item(account, kind, id),
        }
    }

    fn bindings(&self, account: &str, script: &str) -> Result<Vec<Binding>, String> {
        match self {
            Source::Api(c) => c.bindings(account, script),
            Source::Cf(c) => c.bindings(account, script),
        }
    }

    fn span(&self) -> Span {
        match self {
            Source::Api(c) => c.span(),
            Source::Cf(c) => c.span,
        }
    }

    fn over(self, span: Span) -> Source {
        match self {
            Source::Api(c) => Source::Api(c.over(span)),
            Source::Cf(c) => Source::Cf(Cf { span, ..c }),
        }
    }

    fn certificates(&self, account: &str, zone: &str) -> Result<Vec<Certificate>, String> {
        match self {
            Source::Api(c) => c.certificates(zone),
            Source::Cf(c) => c.certificates(account, zone),
        }
    }

    fn deployments(&self, account: &str, script: &str) -> Result<Vec<Deployment>, String> {
        match self {
            Source::Api(c) => c.deployments(account, script),
            Source::Cf(c) => c.deployments(account, script),
        }
    }

    /// Say on each domain's row how long its certificate still has. One that cannot be read stays as listed.
    fn add_expiry(&self, account: &str, rows: &mut [Row]) {
        for batch in rows.chunks_mut(D1_AT_ONCE) {
            std::thread::scope(|s| {
                for row in batch {
                    s.spawn(move || {
                        let Ok(packs) = self.certificates(account, &row.id) else { return };
                        let Some(first) = packs.iter().find(|p| p.status == "active") else { return };
                        row.detail = format!("{}  ·  {}", row.detail, records::expiry(first.days_left));
                    });
                }
            });
        }
    }

    fn d1_queries(&self, account: &str, id: &str) -> Result<Vec<Query>, String> {
        match self {
            Source::Api(c) => c.d1_queries(account, id),
            Source::Cf(c) => c.d1_queries(account, id),
        }
    }

    fn worker_health(&self, account: &str, script: &str) -> Result<Health, String> {
        match self {
            Source::Api(c) => c.worker_health(account, script),
            Source::Cf(c) => c.worker_health(account, script),
        }
    }

    /// Put each database's table count and size in front of its row. One that cannot be read stays as listed.
    fn add_d1_sizes(&self, account: &str, rows: &mut [Row]) {
        for batch in rows.chunks_mut(D1_AT_ONCE) {
            std::thread::scope(|s| {
                for row in batch {
                    s.spawn(move || {
                        let Ok(fields) = self.item(account, Kind::D1, &row.id) else { return };
                        let number = |key: &str| fields.iter().find(|f| f.0 == key).and_then(|f| f.1.parse::<u64>().ok());
                        let tables = number("num_tables").map(|n| tr!("{n} tables", "{n} bảng"));
                        let size = number("file_size").map(dashboard::bytes);
                        let parts = [tables, size, Some(std::mem::take(&mut row.detail))];
                        row.detail = parts.into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
                        row.info.extend(fields.into_iter().filter(|f| f.0 == "num_tables" || f.0 == "file_size"));
                    });
                }
            });
        }
    }
}

#[derive(Clone)]
pub struct Cloud {
    store: Arc<dyn TokenStore>,
    base: String,
    /// Remembers a command line login; absent means the API token.
    mode_file: PathBuf,
    /// Looked up from the login shell the first time it is needed.
    shell: Arc<OnceLock<Shell>>,
    cache: Arc<Mutex<Cache>>,
}

impl Default for Cloud {
    fn default() -> Self {
        let dir = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/ops-toolbox");
        Cloud { store: Arc::new(SystemStore), base: API_BASE.into(), mode_file: dir.join("cloudflare-auth"), shell: Arc::default(), cache: Arc::default() }
    }
}

impl Cloud {
    pub fn with_parts(store: Arc<dyn TokenStore>, base: &str, mode_file: PathBuf, shell: Shell) -> Cloud {
        Cloud { store, base: base.into(), mode_file, shell: Arc::new(OnceLock::from(shell)), cache: Arc::default() }
    }

    fn shell(&self) -> &Shell {
        self.shell.get_or_init(|| Shell { path: login_shell_path(), cwd: std::env::temp_dir() })
    }

    pub fn auth(&self) -> Auth {
        std::fs::read_to_string(&self.mode_file)
            .ok()
            .and_then(|s| Tool::from_name(s.trim()))
            .map_or(Auth::Token, Auth::Cli)
    }

    /// Drop everything fetched, so the next load asks Cloudflare again.
    pub fn forget(&self) {
        *self.cache() = Cache::default();
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_auth(&self, auth: Auth) -> Result<(), String> {
        self.forget();
        match auth {
            Auth::Cli(t) => ops_core::atomic_write(&self.mode_file, t.name()).map_err(|e| e.to_string()),
            Auth::Token => match std::fs::remove_file(&self.mode_file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            },
        }
    }

    /// Verify the token first; store it only if Cloudflare accepts it and it can see at least one account.
    pub fn save_token(&self, token: &str) -> Result<(), String> {
        let token = token.trim();
        if !valid_token(token) {
            return Err(tr!("That does not look like a token (paste the whole API token)", "Token không đúng dạng (hãy dán nguyên chuỗi API token)"));
        }
        if Client::with_base(&self.base, token).accounts()?.is_empty() {
            return Err(tr!("The token sees no account. Add Account → Account Settings → Read", "Token không thấy account nào. Thêm quyền Account → Account Settings → Read"));
        }
        self.store.save(token)?;
        self.set_auth(Auth::Token)
    }

    /// Use the tool's login. An existing login is reused as is; the browser opens only when there is none.
    pub fn connect(&self, tool: Tool, on_line: OnLine) -> Result<Connect, String> {
        let shell = self.shell();
        let Some(bin) = shell.find(tool.name()) else { return Ok(Connect::Missing(tool)) };
        let logged_in = |bin: &str| match tool {
            Tool::Wrangler => shell.wrangler_token(bin).map(drop),
            Tool::Cf => shell.cf_accounts(bin).map(drop),
        };
        if logged_in(&bin).is_err() {
            shell.login(tool, &bin, on_line)?;
            logged_in(&bin)?;
        }
        self.set_auth(Auth::Cli(tool))?;
        Ok(Connect::Ready)
    }

    pub fn install(&self, tool: Tool, on_line: OnLine) -> Result<(), String> {
        self.shell().install(tool, on_line)
    }

    /// Stop using Cloudflare here. A tool keeps its own login; only a saved token is deleted.
    pub fn disconnect(&self) -> Result<(), String> {
        match self.auth() {
            Auth::Token => {
                self.forget();
                self.store.delete()
            }
            Auth::Cli(_) => self.set_auth(Auth::Token),
        }
    }

    /// `None` = nothing to connect with yet.
    fn source(&self) -> Result<Option<Source>, String> {
        let api = |token: String| Source::Api(Client::with_base(&self.base, &token));
        match self.auth() {
            Auth::Token => Ok(self.store.load()?.map(api)),
            Auth::Cli(tool) => {
                let shell = self.shell();
                let bin = shell.find(tool.name()).ok_or_else(|| tr!("{} is not installed", "Chưa cài {}", tool.name()))?;
                Ok(Some(match tool {
                    Tool::Wrangler => api(shell.wrangler_token(&bin)?),
                    Tool::Cf => Source::Cf(Cf { shell: shell.clone(), bin, span: Span::default() }),
                }))
            }
        }
    }

    /// Fetch what one tab needs, and nothing else. An empty or unknown `account` falls back to the first one.
    /// `None` = nothing to connect with yet.
    pub fn load(&self, account: &str, tab: Option<Kind>, span: Span) -> Result<Option<Page>, String> {
        let Some(source) = self.source()? else { return Ok(None) };
        let source = source.over(span);
        let accounts = self.accounts_of(&source)?;
        let id = accounts
            .iter()
            .find(|a| a.id == account)
            .or_else(|| accounts.first())
            .map(|a| a.id.clone())
            .ok_or_else(|| tr!("This login sees no account", "Đăng nhập này không thấy account nào"))?;
        {
            let mut c = self.cache();
            if c.account != id {
                *c = Cache { account: id.clone(), ..Cache::default() };
            }
            c.accounts = Some(accounts.clone());
        }
        let section = tab.map(|kind| self.section(&source, &id, kind));
        let wants = |k: Kind| tab.is_none() || tab == Some(k);
        let mut stats = Stats { workers: Ok(Workers { days: Vec::new(), top: Vec::new() }), traffic: Ok(Vec::new()), storage: Ok(Vec::new()) };
        let mut plan = None;
        std::thread::scope(|s| {
            let p = tab.is_none().then(|| s.spawn(|| self.plan(&source, &id)));
            let w = wants(Kind::Workers).then(|| s.spawn(|| self.workers(&source, &id)));
            let t = wants(Kind::Zones).then(|| s.spawn(|| self.traffic(&source, &id)));
            if wants(Kind::R2) {
                stats.storage = self.storage(&source, &id);
            }
            let lost = || tr!("internal error", "lỗi nội bộ");
            if let Some(w) = w {
                stats.workers = w.join().unwrap_or_else(|_| Err(lost()));
            }
            if let Some(t) = t {
                stats.traffic = t.join().unwrap_or_else(|_| Err(lost()));
            }
            if let Some(p) = p {
                plan = Some(p.join().unwrap_or_else(|_| Err(lost())));
            }
        });
        let rankings = match &section {
            // Nothing to compare when the list failed or is empty.
            Some(Section { kind, rows: Ok(rows) }) if !rows.is_empty() => self.rankings(&source, &id, *kind, rows),
            _ => Ok(Vec::new()),
        };
        let status = match &section {
            Some(Section { kind: Kind::Zones, rows: Ok(rows) }) if !rows.is_empty() => Some(self.status(&source, &id, rows)),
            _ => None,
        };
        let security = match &section {
            Some(Section { kind: Kind::Zones, rows: Ok(rows) }) if !rows.is_empty() => Some(self.security(&source, &id, rows)),
            _ => None,
        };
        let auth = self.auth();
        let worth_showing = |e: &String| !hidden(auth, e);
        let rankings = rankings.or_else(|e| if worth_showing(&e) { Err(e) } else { Ok(Vec::new()) });
        let status = status.filter(|r| r.as_ref().err().is_none_or(worth_showing));
        let security = security.filter(|r| r.as_ref().err().is_none_or(worth_showing));
        let plan = plan.filter(|r| r.as_ref().err().is_none_or(worth_showing)).map(|r| {
            r.map(|mut p| {
                p.errors.retain(worth_showing);
                p
            })
        });
        Ok(Some(Page { security, status, rankings, auth, accounts, account_id: id, tab, section, stats, plan }))
    }

    fn accounts_of(&self, source: &Source) -> Result<Vec<Account>, String> {
        let cached = self.cache().accounts.clone();
        if let Some(a) = cached {
            return Ok(a);
        }
        let accounts = match source {
            Source::Api(c) => c.accounts()?,
            Source::Cf(c) => c.shell.cf_accounts(&c.bin)?,
        };
        self.cache().accounts = Some(accounts.clone());
        Ok(accounts)
    }

    fn connected(&self) -> Result<Source, String> {
        self.source()?.ok_or_else(|| tr!("Cloudflare is not connected. Connect it in Ops Toolbox first", "Chưa kết nối Cloudflare. Hãy kết nối trong Ops Toolbox trước"))
    }

    /// Every account the login sees.
    pub fn accounts(&self) -> Result<Vec<Account>, String> {
        self.accounts_of(&self.connected()?)
    }

    /// Names of one account's Workers, to choose whose logs to read.
    pub fn worker_names(&self, account: &str) -> Result<Vec<String>, String> {
        let source = self.connected()?;
        {
            let mut c = self.cache();
            if c.account != account {
                *c = Cache { account: account.to_string(), accounts: c.accounts.take(), ..Cache::default() };
            }
        }
        Ok(self.section(&source, account, Kind::Workers).rows?.into_iter().map(|r| r.title).collect())
    }

    /// Recent log events of one account's Workers, secrets masked.
    pub fn logs(&self, account: &str, query: &LogQuery) -> Result<Vec<serde_json::Value>, String> {
        match self.connected()? {
            Source::Api(c) => c.logs(account, query),
            Source::Cf(c) => c.logs(account, query),
        }
    }

    // Each of these answers from the cache when it can; the lock is not held while fetching.

    fn section(&self, source: &Source, account: &str, kind: Kind) -> Section {
        let hit = self.cache().sections.get(&kind).cloned();
        if let Some(rows) = hit {
            return Section { kind, rows: Ok(rows) };
        }
        let mut section = source.section(account, kind);
        if let (Kind::D1, Ok(rows)) = (kind, &mut section.rows) {
            source.add_d1_sizes(account, rows);
        }
        if let (Kind::Zones, Ok(rows)) = (kind, &mut section.rows) {
            source.add_expiry(account, rows);
        }
        if let Ok(rows) = &section.rows {
            let mut c = self.cache();
            if c.account == account {
                c.sections.insert(kind, rows.clone());
            }
        }
        section
    }

    fn workers(&self, source: &Source, account: &str) -> Result<Workers, String> {
        self.part(account, |c| &mut c.of(source.span()).workers, || match source {
            Source::Api(c) => c.workers_stats(account),
            Source::Cf(c) => c.workers_stats(account),
        })
    }

    /// The API needs the zone ids; `cf` asks for the whole account.
    fn traffic(&self, source: &Source, account: &str) -> Result<Vec<Day>, String> {
        self.part(account, |c| &mut c.of(source.span()).traffic, || match source {
            Source::Api(c) => {
                let zones = self.section(source, account, Kind::Zones).rows?;
                c.traffic_stats(&zones.into_iter().map(|r| r.id).collect::<Vec<_>>())
            }
            Source::Cf(c) => c.traffic_stats(account),
        })
    }

    fn storage(&self, source: &Source, account: &str) -> Result<Vec<(String, u64)>, String> {
        self.part(account, |c| &mut c.of(source.span()).storage, || match source {
            Source::Api(c) => c.storage_stats(account),
            Source::Cf(c) => c.storage_stats(account),
        })
    }

    fn plan(&self, source: &Source, account: &str) -> Result<PlanUsage, String> {
        self.part(account, |c| &mut c.plan, || match source {
            Source::Api(c) => c.plan_usage(account),
            Source::Cf(c) => c.plan_usage(account),
        })
    }

    fn status(&self, source: &Source, account: &str, zones: &[Row]) -> Result<Vec<StatusDay>, String> {
        self.part(account, |c| &mut c.of(source.span()).status, || match source {
            Source::Api(c) => c.status_days(&zones.iter().map(|r| r.id.clone()).collect::<Vec<_>>()),
            Source::Cf(c) => c.status_days(account),
        })
    }

    fn security(&self, source: &Source, account: &str, zones: &[Row]) -> Result<Vec<SecurityEvent>, String> {
        self.part(account, |c| &mut c.of(source.span()).security, || match source {
            Source::Api(c) => c.security(&zones.iter().map(|r| r.id.clone()).collect::<Vec<_>>()),
            Source::Cf(c) => c.security(account),
        })
    }

    /// Read every Worker's bindings once. A failure is reported and nothing is kept, so it is retried.
    fn bindings(&self, source: &Source, account: &str) -> Result<Arc<AllBindings>, String> {
        self.part(account, |c| &mut c.bindings, || {
            let workers = self.section(source, account, Kind::Workers).rows?;
            let mut all = Vec::new();
            for batch in workers.chunks(WORKERS_AT_ONCE) {
                std::thread::scope(|s| {
                    let asked: Vec<_> = batch.iter().map(|w| (w, s.spawn(move || source.bindings(account, &w.title)))).collect();
                    for (w, answer) in asked {
                        let list = answer.join().unwrap_or_else(|_| Err(tr!("internal error", "lỗi nội bộ")))?;
                        all.push((w.title.clone(), list));
                    }
                    Ok::<(), String>(())
                })?;
            }
            Ok(Arc::new(all))
        })
    }

    /// Both directions of one resource's connections, with ids turned into names.
    fn links(&self, source: &Source, account: &str, kind: Kind, row: &Row) -> Result<Vec<(String, String)>, String> {
        if matches!(kind, Kind::Zones | Kind::Pages | Kind::Tunnels) {
            return Ok(Vec::new());
        }
        let all = self.bindings(source, account)?;
        if kind != Kind::Workers {
            return Ok(dashboard::used_by(kind, row, &all));
        }
        let own = all.iter().find(|w| w.0 == row.title).map_or(&[][..], |w| w.1.as_slice());
        // Only the lists this Worker's bindings point into are asked for.
        let mut names = HashMap::new();
        for (wanted, kind) in [("d1", Kind::D1), ("kv_namespace", Kind::Kv), ("durable_object_namespace", Kind::DurableObjects)] {
            if own.iter().any(|b| b.kind == wanted) {
                let rows = self.section(source, account, kind).rows.unwrap_or_default();
                names.extend(rows.into_iter().map(|r| ((kind, r.id), r.title)));
            }
        }
        Ok(dashboard::uses(&row.title, &all, |kind, id| names.get(&(kind, id.to_string())).cloned()))
    }

    fn rankings(&self, source: &Source, account: &str, kind: Kind, rows: &[Row]) -> Result<Vec<Ranking>, String> {
        let hit = self.cache().of(source.span()).rankings.get(&kind).cloned();
        if let Some(v) = hit {
            return Ok(v);
        }
        let v = match source {
            Source::Api(c) => c.rankings(account, kind, &rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>()),
            Source::Cf(c) => c.rankings(account, kind),
        }?;
        let mut c = self.cache();
        if c.account == account {
            c.of(source.span()).rankings.insert(kind, v.clone());
        }
        Ok(v)
    }

    fn part<T: Clone>(
        &self,
        account: &str,
        slot: impl Fn(&mut Cache) -> &mut Option<T>,
        fetch: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let hit = slot(&mut self.cache()).clone();
        if let Some(v) = hit {
            return Ok(v);
        }
        let v = fetch()?;
        let mut c = self.cache();
        if c.account == account {
            *slot(&mut c) = Some(v.clone());
        }
        Ok(v)
    }

    /// One resource of a tab already loaded. Each part fails on its own.
    pub fn detail(&self, kind: Kind, id: &str, span: Span) -> Result<Detail, String> {
        let (account, row) = {
            let c = self.cache();
            let row = c.sections.get(&kind).and_then(|rows| rows.iter().find(|r| r.id == id)).cloned();
            (c.account.clone(), row)
        };
        let row = row.ok_or_else(|| tr!("Refresh the list and try again", "Hãy làm mới danh sách rồi thử lại"))?;
        let source = self.source()?.ok_or_else(|| tr!("No token yet", "Chưa có token"))?.over(span);
        // Workers and buckets are addressed by name, everything else by id.
        let key = if matches!(kind, Kind::Workers | Kind::R2) { row.title.as_str() } else { row.id.as_str() };

        let mut errors = Vec::new();
        let mut info: BTreeMap<String, String> = row.info.iter().cloned().collect();
        let (more, usage, queries, health) = std::thread::scope(|s| {
            let item = s.spawn(|| source.item(&account, kind, key));
            let queries = (kind == Kind::D1).then(|| s.spawn(|| source.d1_queries(&account, key)));
            let health = (kind == Kind::Workers).then(|| s.spawn(|| source.worker_health(&account, key)));
            let usage = match &source {
                Source::Api(c) => c.usage(&account, kind, key),
                Source::Cf(c) => c.usage(&account, kind, key),
            };
            let lost = || tr!("internal error", "lỗi nội bộ");
            (
                item.join().unwrap_or_else(|_| Err(lost())),
                usage,
                queries.map(|q| q.join().unwrap_or_else(|_| Err(lost()))),
                health.map(|h| h.join().unwrap_or_else(|_| Err(lost()))),
            )
        });
        match more {
            Ok(fields) => info.extend(fields),
            Err(e) => errors.push(e),
        }
        let mut charts = Vec::new();
        match usage {
            Ok(u) => {
                charts = dashboard::usage_charts(kind, &u, span);
                info.extend(u.levels.iter().map(|(k, v)| (k.to_string(), v.to_string())));
                errors.extend(Some(u.warning).filter(|w| !w.is_empty()));
            }
            Err(e) => errors.push(e),
        }
        let mut extra = Vec::new();
        match health {
            Some(Ok(h)) => {
                let (fields, chart) = dashboard::health(&h);
                extra = fields;
                charts.extend(chart);
            }
            Some(Err(e)) => errors.push(e),
            None => {}
        }
        let queries = match queries {
            Some(Ok(q)) => dashboard::query_lines(&q),
            Some(Err(e)) => {
                errors.push(e);
                Vec::new()
            }
            None => Vec::new(),
        };
        let links = self.links(&source, &account, kind, &row).unwrap_or_else(|e| {
            errors.push(e);
            Vec::new()
        });
        if kind == Kind::Zones {
            // The cache holds every listed domain, so ask for all of them.
            let zones = self.cache().sections.get(&Kind::Zones).cloned().unwrap_or_default();
            let status = self.status(&source, &account, &zones);
            charts.extend(dashboard::status_charts(&status, std::slice::from_ref(&row), Some(&row.id), span));
            let security = self.security(&source, &account, &zones);
            charts.extend(dashboard::security_charts(&security, std::slice::from_ref(&row), Some(&row.id), span));
        }
        let mut certificates = Vec::new();
        let mut deployments = Vec::new();
        let read = match kind {
            Kind::Zones => source.certificates(&account, &row.id).map(|c| certificates = c),
            Kind::Workers => source.deployments(&account, key).map(|d| deployments = d),
            _ => Ok(()),
        };
        errors.extend(read.err());
        let records = match kind {
            Kind::Zones => self.dns(&row.id).unwrap_or_else(|e| {
                errors.push(e);
                Vec::new()
            }),
            _ => Vec::new(),
        };
        let mut fields: Vec<(String, String)> = extra;
        fields.extend(info.iter().filter_map(|(k, v)| dashboard::field(k, v)));
        let auth = self.auth();
        errors.retain(|e| !hidden(auth, e));
        charts.retain(|c| c.error.is_empty() || !hidden(auth, &c.error));
        Ok(Detail { fields, charts, records, queries, links, deployments, certificates, errors })
    }

    pub fn dns(&self, zone: &str) -> Result<Vec<Row>, String> {
        match self.source()?.ok_or_else(|| tr!("No token yet", "Chưa có token"))? {
            Source::Api(c) => c.dns_records(zone),
            Source::Cf(c) => c.dns_records(zone),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Mem(Mutex<Option<String>>);
    impl TokenStore for Mem {
        fn load(&self) -> Result<Option<String>, String> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn save(&self, t: &str) -> Result<(), String> {
            *self.0.lock().unwrap() = Some(t.into());
            Ok(())
        }
        fn delete(&self) -> Result<(), String> {
            *self.0.lock().unwrap() = None;
            Ok(())
        }
    }

    fn shell(d: &tempfile::TempDir) -> Shell {
        Shell { path: format!("{}:/usr/bin:/bin", d.path().display()), cwd: d.path().into() }
    }

    #[test]
    fn connects_with_an_existing_cli_login_without_logging_in_again() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let c = Cloud::with_parts(Arc::new(Mem::default()), "http://127.0.0.1:1", d.path().join("auth"), shell(&d));
        let quiet: OnLine = Arc::new(|_| {});
        assert_eq!(c.connect(Tool::Cf, quiet.clone()).unwrap(), Connect::Missing(Tool::Cf));
        assert_eq!(c.auth(), Auth::Token);

        let cf = d.path().join("cf");
        let script = r#"#!/bin/sh
case "$*" in
  "auth whoami") echo '{"authenticated":true,"accounts":[{"id":"a1","name":"Me"}]}';;
  "auth login") echo "must not be called" >&2; exit 1;;
  analytics*) echo sql >> calls; echo '{"data":[]}';;
  "accounts subscriptions get") echo plan >> calls; echo '[]';;
  *) echo "$1" >> calls; echo '[]';;
esac"#;
        std::fs::write(&cf, script).unwrap();
        std::fs::set_permissions(&cf, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(c.connect(Tool::Cf, quiet).unwrap(), Connect::Ready);
        // The overview asks for the three statistics and lists nothing.
        let calls = || {
            let mut v: Vec<String> = std::fs::read_to_string(d.path().join("calls")).unwrap_or_default().lines().map(String::from).collect();
            v.sort();
            let _ = std::fs::remove_file(d.path().join("calls"));
            v
        };
        let o = c.load("", None, Span::Week).unwrap().unwrap();
        assert_eq!((o.auth, o.account_id.as_str(), o.section), (Auth::Cli(Tool::Cf), "a1", None));
        assert_eq!(calls(), ["plan", "sql", "sql", "sql", "sql", "sql", "sql", "sql"]);
        // A service tab lists only that service, and reuses statistics already fetched.
        assert!(c.load("a1", Some(Kind::D1), Span::Week).unwrap().unwrap().section.is_some());
        assert_eq!(calls(), ["d1"]);
        c.load("a1", Some(Kind::Workers), Span::Week).unwrap();
        assert_eq!(calls(), ["workers"]);
        c.load("a1", Some(Kind::D1), Span::Week).unwrap();
        assert!(calls().is_empty(), "cached");
        assert!(c.detail(Kind::D1, "missing", Span::Week).unwrap_err().contains("Refresh"));
        c.forget();
        c.load("a1", Some(Kind::D1), Span::Week).unwrap();
        assert_eq!(calls(), ["d1"]);
        c.disconnect().unwrap();
        assert_eq!(c.auth(), Auth::Token);
        assert_eq!(c.load("", None, Span::Week).unwrap(), None);
    }

    /// cf's list says `num_tables: 0` for every database; only `get` has the real number.
    #[test]
    fn d1_table_counts_come_from_get_not_from_the_list() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let c = Cloud::with_parts(Arc::new(Mem::default()), "http://127.0.0.1:1", d.path().join("auth"), shell(&d));
        let cf = d.path().join("cf");
        let script = r#"#!/bin/sh
case "$*" in
  "auth whoami") echo '{"authenticated":true,"accounts":[{"id":"a1","name":"Me"}]}';;
  "d1 list --per-page 100") echo '[{"uuid":"a","name":"one","num_tables":0,"created_at":"2026-12-16T00:00:00Z"},{"uuid":"b","name":"two","num_tables":0,"created_at":"2026-11-18T00:00:00Z"}]';;
  "d1 get a") echo '{"uuid":"a","num_tables":6,"file_size":86016}';;
  *) echo 'no' >&2; exit 1;;
esac"#;
        std::fs::write(&cf, script).unwrap();
        std::fs::set_permissions(&cf, std::fs::Permissions::from_mode(0o755)).unwrap();
        c.connect(Tool::Cf, Arc::new(|_| {})).unwrap();
        let rows = c.load("a1", Some(Kind::D1), Span::Week).unwrap().unwrap().section.unwrap().rows.unwrap();
        assert_eq!(rows[0].detail, "6 tables  ·  84 KB  ·  created 2026-12-16");
        assert_eq!(rows[1].detail, "created 2026-11-18", "unknown is left out, never shown as 0");
        assert!(!rows[1].info.iter().any(|f| f.0 == "num_tables"), "{rows:?}");
    }

    #[test]
    fn domain_and_worker_details_carry_certificates_security_and_deployments() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let c = Cloud::with_parts(Arc::new(Mem::default()), "http://127.0.0.1:1", d.path().join("auth"), shell(&d));
        let cf = d.path().join("cf");
        let today = Span::Day.labels().pop().unwrap().replace('T', " ");
        let script = r#"#!/bin/sh
case "$*" in
  "auth whoami") echo '{"authenticated":true,"accounts":[{"id":"a1","name":"Me"}]}';;
  "zones list"*) echo '[{"id":"z1","name":"a.dev","status":"active","plan":{"name":"Free"}}]';;
  "ssl certificate-packs list --zone z1") echo '[{"type":"universal","status":"active","hosts":["a.dev"],"certificates":[{"expires_on":"2000-01-01T00:00:00Z"}]}]';;
  *securityAction*) echo '{"data":[{"zoneTag":"z1","day":"TODAY:00:00","action":"block","path":"/wp-login.php","n":3}]}';;
  "workers list"*) echo '[{"id":"x","name":"api"}]';;
  "workers deployments list --script-name api") echo '{"deployments":[{"created_on":"2026-12-20T10:00:00Z","source":"wrangler","versions":[{"version_id":"0123456789","percentage":100}]}]}';;
  analytics*) echo '{"data":[]}';;
  *) echo '[]';;
esac"#;
        std::fs::write(&cf, script.replace("TODAY", &today)).unwrap();
        std::fs::set_permissions(&cf, std::fs::Permissions::from_mode(0o755)).unwrap();
        c.connect(Tool::Cf, Arc::new(|_| {})).unwrap();

        let page = c.load("a1", Some(Kind::Zones), Span::Day).unwrap().unwrap();
        let rows = page.section.unwrap().rows.unwrap();
        assert!(rows[0].detail.ends_with("certificate expired"), "{}", rows[0].detail);
        assert_eq!(page.security.unwrap().unwrap()[0].requests, 3);
        let zone = c.detail(Kind::Zones, "z1", Span::Day).unwrap();
        assert_eq!(zone.certificates.len(), 1);
        let per_hour = zone.charts.iter().find(|c| c.title.starts_with("Security events")).unwrap();
        assert_eq!((per_hour.bars.len(), per_hour.bars[23].value.as_str()), (24, "3"), "{per_hour:?}");

        c.load("a1", Some(Kind::Workers), Span::Week).unwrap();
        let worker = c.detail(Kind::Workers, "x", Span::Week).unwrap();
        assert_eq!(worker.deployments[0].versions, [("01234567".to_string(), 100)]);
        assert_eq!(c.worker_names("a1").unwrap(), ["api"]);
    }

    #[test]
    fn what_the_login_cannot_read_is_left_out_and_real_failures_are_not() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let c = Cloud::with_parts(Arc::new(Mem::default()), "http://127.0.0.1:1", d.path().join("auth"), shell(&d));
        let cf = d.path().join("cf");
        let script = r#"#!/bin/sh
fail() { echo "│ $1" >&2; exit 1; }
case "$*" in
  "auth whoami") echo '{"authenticated":true,"accounts":[{"id":"a1","name":"Me"}]}';;
  "kv namespaces list"*) echo '[{"id":"ns1","title":"sessions"}]';;
  *states.kvStorage*) fail 'Status code: 503 Body: "Sorry, we were unable to evaluate your query."';;
  "workers list"*) echo '[{"id":"x","name":"api"}]';;
  "workers deployments"*) fail 'Authentication error';;
  *quantileExactWeighted*) fail '500 something broke';;
  analytics*) echo '{"data":[]}';;
  *) echo '[]';;
esac"#;
        std::fs::write(&cf, script).unwrap();
        std::fs::set_permissions(&cf, std::fs::Permissions::from_mode(0o755)).unwrap();
        c.connect(Tool::Cf, Arc::new(|_| {})).unwrap();
        c.load("a1", Some(Kind::Kv), Span::Week).unwrap();
        assert_eq!(c.detail(Kind::Kv, "ns1", Span::Week).unwrap().errors, Vec::<String>::new());
        c.load("a1", Some(Kind::Workers), Span::Week).unwrap();
        let errors = c.detail(Kind::Workers, "x", Span::Week).unwrap().errors;
        assert!(errors.len() == 1 && errors[0].contains("something broke"), "{errors:?}");
        assert!(!hidden(Auth::Token, "The token lacks the permission X"), "a token can be given it");
    }

    #[test]
    fn without_token_nothing_is_called_and_bad_tokens_are_not_saved() {
        let mem = Arc::new(Mem::default());
        // Nothing listens on port 1: a network call would surface as an error instead of None.
        let d = tempfile::tempdir().unwrap();
        let c = Cloud::with_parts(mem.clone(), "http://127.0.0.1:1", d.path().join("auth"), shell(&d));
        assert_eq!(c.load("", None, Span::Week).unwrap(), None);
        assert!(c.dns("z").unwrap_err().contains("No token"));
        assert!(c.save_token("short").unwrap_err().contains("look like"));
        assert!(c.save_token(&"a".repeat(40)).unwrap_err().contains("could not reach"));
        assert_eq!(mem.load().unwrap(), None, "an unverified token is not saved");
    }
}

# EvUp DevOps v1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** App macOS native (Rust + Slint) chọn AWS profile, tự kiểm tra đăng nhập, đặt kube `current-context` mặc định.

**Architecture:** Cargo workspace; `core`/`aws`/`k8s`/`app` không phụ thuộc Slint, `gui` nối Slint với `app`. Việc chậm (gọi `aws`) chạy ở thread nền, gửi kết quả về UI qua `slint::invoke_from_event_loop`.

**Tech Stack:** Rust 1.99, Slint (bản mới nhất trên crates.io, tra docs bằng Context7 trước khi viết code Slint), `serde` + một crate YAML còn được bảo trì, `tempfile` cho test.

**Spec:** `docs/superpowers/specs/2026-12-17-evup-devops-design.md`

Thư mục chưa là git repo và người dùng chưa yêu cầu commit, nên plan không có bước commit. Không commit trừ khi người dùng bảo.

## Global Constraints
- Chỉ macOS; gọi `aws` CLI v2 bên ngoài, không nhúng AWS SDK.
- Không bao giờ đọc/ghi giá trị secret trong `~/.aws/credentials`: chỉ lấy tên section.
- Không sửa `~/.aws/config`. Chỉ sửa `~/.kube/config` ở dòng `current-context:`, ghi atomic (file tạm + rename), giữ nguyên phần còn lại.
- File env: `~/.config/evup-devops/env` chứa `export AWS_PROFILE=<tên>`.
- Check login: `aws sts get-caller-identity --profile X`, có timeout (10s).
- Tự check nền chỉ cho profile không tương tác (Static, Sso, LoginSession); Role/Other chỉ khi bấm. Check khi mở app, khi focus, và mỗi 60s cho profile đang chọn.
- Context tên chứa `prod` (không phân biệt hoa thường) là PROD; đặt PROD làm mặc định phải qua hộp xác nhận.
- Mọi hàm I/O nhận đường dẫn/command làm tham số để test được bằng `tempfile`.
- Dùng `cargo test --workspace` làm lệnh kiểm tra chung.

## Review Focus
1. `[default]` và `[profile x]` trong config, `[x]` trong credentials, có comment/dòng trống → profile gộp đúng, không trùng.
2. `aws` không cài hoặc `sts` treo → trạng thái `Error`/timeout, UI không đơ.
3. kubeconfig thiếu file, không có `current-context`, hoặc giá trị là ARN chứa `:` và `/` → không panic, ghi đúng.
4. Tên profile có ký tự đặc biệt (khoảng trắng, `'`) → file env quote shell an toàn.
5. Tên chứa `prod` lẫn trong từ khác (`product-dev`) vẫn bị coi PROD (chấp nhận, thiên về an toàn) → test ghi rõ hành vi.

---

### Task 1: Workspace skeleton + `core`

**Files:**
- Create: `Cargo.toml` (workspace, `resolver = "2"`, members `crates/*`, `xtask`), `crates/core/{Cargo.toml,src/lib.rs}`, `.gitignore` (`target/`)
- Test: `crates/core/src/lib.rs` (module tests)

**Interfaces:**
- Produces:
  - `pub enum Error { Io(std::io::Error), Parse(String), Command(String), Timeout }` (impl `Display`, `std::error::Error`, `From<io::Error>`)
  - `pub type Result<T> = std::result::Result<T, Error>`
  - `pub struct CmdOutput { pub status_ok: bool, pub stdout: String, pub stderr: String }`
  - `pub fn run_cmd(program: &str, args: &[&str], timeout: Duration) -> Result<CmdOutput>`
  - `pub fn atomic_write(path: &Path, contents: &str) -> Result<()>` (tạo thư mục cha, ghi file tạm cùng thư mục rồi rename)

- [ ] **Step 1: Test** `run_cmd_captures_stdout` (`echo hi` → `stdout.trim()=="hi"`, `status_ok`), `run_cmd_times_out` (`sleep 5` với timeout 200ms → `Err(Error::Timeout)`), `run_cmd_missing_program_is_error`, `atomic_write_creates_parent_and_replaces` (ghi 2 lần, đọc lại = lần 2).
- [ ] **Step 2:** `cargo test -p evup-core` → FAIL (chưa có hàm).
- [ ] **Step 3:** Implement theo Interfaces. `run_cmd` spawn tiến trình, đọc output ở thread riêng, poll `try_wait` đến hết timeout rồi `kill`.
- [ ] **Step 4:** `cargo test -p evup-core` → PASS.

### Task 2: `aws` — parse profile

**Files:** Create `crates/aws/{Cargo.toml,src/lib.rs,src/profile.rs}`; test trong `profile.rs`.

**Interfaces:**
- Consumes: `evup_core::Result`
- Produces:
  - `pub enum ProfileKind { Static, Sso, LoginSession, Role, Other }`
  - `pub struct Profile { pub name: String, pub kind: ProfileKind, pub region: Option<String> }`
  - `pub fn parse_profiles(config: &str, credentials: &str) -> Vec<Profile>` (sắp theo tên, không trùng)
  - `pub fn load_profiles(config_path: &Path, credentials_path: &Path) -> Result<Vec<Profile>>` (file thiếu = coi như rỗng)
  - `impl ProfileKind { pub fn auto_checkable(&self) -> bool }` (true cho Static/Sso/LoginSession)

- [ ] **Step 1: Test** (dùng dữ liệu thật của máy):
  - `config="[profile stock-dev]\nregion = ap-northeast-1\n[profile stock-dev-oauth]\nlogin_session = arn:aws:iam::1:user/x\nregion = ap-northeast-1\n"`, `credentials="[stock-dev]\naws_access_key_id = X\n"` → `stock-dev` là `Static` (có trong credentials), `stock-dev-oauth` là `LoginSession`, region đúng.
  - `sso_session`/`sso_start_url` → `Sso`; `role_arn` hoặc `source_profile` → `Role`; `[default]` → tên `default`; comment `#`/`;` và dòng trống bị bỏ qua; profile chỉ có trong credentials xuất hiện đúng 1 lần; test khẳng định không có field nào chứa giá trị `aws_access_key_id`.
  - `auto_checkable`: Role/Other=false.
- [ ] **Step 2:** `cargo test -p evup-aws` → FAIL.
- [ ] **Step 3:** Parser INI viết tay (không crate), thứ tự ưu tiên kind: Role > LoginSession > Sso > Static > Other.
- [ ] **Step 4:** PASS.

### Task 3: `aws` — check login & login

**Files:** Create `crates/aws/src/login.rs`; export từ `lib.rs`.

**Interfaces:**
- Consumes: `Profile`, `evup_core::run_cmd`
- Produces:
  - `pub enum LoginStatus { LoggedIn { identity: String }, Expired, Error(String), Unknown }`
  - `pub fn check_login_with(aws_bin: &str, profile: &Profile) -> LoginStatus` (timeout 10s)
  - `pub fn check_login(profile: &Profile) -> LoginStatus` (= `check_login_with("aws", ..)`)
  - `pub fn interpret_sts(ok: bool, stdout: &str, stderr: &str) -> LoginStatus` (thuần, để test)
  - `pub fn login_command(profile: &Profile) -> Option<Vec<String>>` (Sso → `["aws","sso","login","--profile",n]`, LoginSession → `["aws","login","--profile",n]`, còn lại `None`)
  - `pub fn start_login(profile: &Profile) -> Result<()>` (spawn không đợi; mở trình duyệt do aws CLI lo)

- [ ] **Step 1: Test** `interpret_sts`: JSON `{"Arn":"arn:aws:iam::1:user/x",...}` + ok → `LoggedIn{identity:"arn:aws:iam::1:user/x"}`; stderr chứa `expired`/`Token has expired`/`SSO session`/`Unable to locate credentials` → `Expired`; lỗi khác → `Error(stderr)`. `check_login_with("/nonexistent/aws", ..)` → `Error`. `check_login_with` với script giả `sleep` dài → `Error` timeout (dùng script tạm trong `tempfile`). `login_command` cho từng kind.
- [ ] **Step 2:** FAIL. **Step 3:** Implement; lấy `Arn` bằng tìm chuỗi/parse JSON bằng `serde_json`. **Step 4:** PASS.

### Task 4: `k8s` — parse context & đặt current-context

**Files:** Create `crates/k8s/{Cargo.toml,src/lib.rs}`; test trong `lib.rs`.

**Interfaces:**
- Consumes: `evup_core::{Result, atomic_write}`
- Produces:
  - `pub struct Context { pub name: String, pub cluster: String, pub is_eks: bool, pub is_prod: bool, pub aws_profile: Option<String> }`
  - `pub struct KubeConfig { pub contexts: Vec<Context>, pub current: Option<String> }`
  - `pub fn parse_kubeconfig(yaml: &str) -> Result<KubeConfig>`
  - `pub fn load_kubeconfig(path: &Path) -> Result<KubeConfig>` (file thiếu = rỗng)
  - `pub fn set_current_context(path: &Path, name: &str) -> Result<()>` (lỗi nếu `name` không tồn tại; sửa/chèn đúng dòng `current-context:` ở top-level, giữ nguyên mọi byte còn lại)
  - `pub fn is_prod_name(name: &str) -> bool`

- [ ] **Step 1: Test** với kubeconfig mẫu 3 context lấy từ máy (`orbstack`, `arn:aws:eks:ap-northeast-1:539516441248:cluster/pic-kabu-dev-eks`, `...prod-eks`; user có `exec.command: aws` + `env AWS_PROFILE`):
  - `is_eks` đúng cho 2 ARN, sai cho `orbstack`; `is_prod` chỉ cho prod-eks; `aws_profile` đọc từ `AWS_PROFILE` của user; `current=="orbstack"`.
  - `is_prod_name("product-dev")==true`, `("PROD")==true`, `("orbstack")==false`.
  - `set_current_context` sang ARN dev → đọc lại `current` đúng; phần còn lại của file giống hệt byte-by-byte (chỉ khác dòng đó); không có `current-context` → được chèn; tên không tồn tại → `Err`, file không đổi; file giá trị ARN có `:`/`/` ghi đúng.
- [ ] **Step 2:** FAIL. **Step 3:** Parse bằng YAML crate; `set_current_context` thao tác theo dòng (không round-trip YAML để giữ định dạng). **Step 4:** PASS.

### Task 5: `app` — state, env file, controller

**Files:** Create `crates/app/{Cargo.toml,src/lib.rs,src/envfile.rs,src/state.rs,src/controller.rs}`

**Interfaces:**
- Consumes: `aws::{Profile, LoginStatus, load_profiles, check_login, start_login}`, `k8s::{Context, load_kubeconfig, set_current_context}`
- Produces:
  - `envfile::render_env(profile: &str) -> String` (`export AWS_PROFILE='<quote an toàn>'\n`)
  - `envfile::write_env(path: &Path, profile: &str) -> Result<()>` (atomic)
  - `envfile::source_hint(path: &Path) -> String` (dòng `[ -f ... ] && source ...` cho `.zshrc`)
  - `pub struct Paths { pub aws_config, pub aws_credentials, pub kubeconfig, pub env_file: PathBuf }` + `Paths::default_home()`
  - `pub struct AppState { pub profiles: Vec<(Profile, LoginStatus)>, pub selected: Option<String>, pub contexts: Vec<Context>, pub current_context: Option<String>, pub error: Option<String> }`
  - `pub struct Controller` với `new(paths: Paths, on_change: impl Fn(AppState) + Send + Sync + 'static) -> Self`, `refresh_all()`, `select_profile(&str)` (ghi env file), `check_profile(&str)` (thủ công, mọi kind), `login_profile(&str)`, `set_default_context(&str)`, `tick()` (check profile đang chọn nếu `auto_checkable`)

- [ ] **Step 1: Test** `render_env("stock-dev")=="export AWS_PROFILE='stock-dev'\n"`; tên có `'` được escape (`'\''`) và `sh -c` eval ra đúng giá trị; `write_env` tạo thư mục cha; controller với `Paths` tạm: `refresh_all` nạp profiles/contexts, `select_profile` ghi env file và cập nhật `selected`, `set_default_context` đổi `current_context` và file kubeconfig; `tick` không check profile Role (dùng đếm lần gọi qua hook check inject được).
- [ ] **Step 2:** FAIL. **Step 3:** Controller giữ `Arc<Mutex<AppState>>`, việc chậm chạy `std::thread::spawn`, sau mỗi thay đổi gọi `on_change(snapshot)`. Cho phép inject hàm check login (trait object hoặc closure) để test. **Step 4:** PASS.

### Task 6: `gui` — Slint UI

**Files:** Create `crates/gui/{Cargo.toml,build.rs,src/main.rs}`, `ui/{app.slint,sidebar.slint,aws_screen.slint,k8s_screen.slint,theme.slint}`

**Interfaces:**
- Consumes: `app::{Controller, AppState, Paths}`
- Produces: binary `evup-devops` (cửa sổ ~720×520).

- [ ] **Step 1:** Tra docs Slint hiện hành bằng Context7 (đường dẫn `.slint` trong `build.rs`, `invoke_from_event_loop`, `Timer`, model).
- [ ] **Step 2:** `theme.slint` (màu/spacing, hỗ trợ dark/light theo hệ thống); `sidebar.slint` (mục AWS, Kubernetes; thêm mục mới = thêm 1 dòng).
- [ ] **Step 3:** `aws_screen.slint`: mỗi dòng profile có chấm trạng thái (xanh/đỏ/xám), tên, region, nút "Dùng", nút "Đăng nhập" (chỉ khi `login_command` có), nút "Kiểm tra"; khung hiển thị `source_hint` kèm nút copy.
- [ ] **Step 4:** `k8s_screen.slint`: mỗi context có nhãn EKS, nhãn PROD đỏ, profile + trạng thái đăng nhập của nó, cảnh báo nếu hết hạn, nút "Đặt mặc định" (PROD → hộp xác nhận trước khi gọi `set_default_context`).
- [ ] **Step 5:** `main.rs`: tạo `Controller`, đẩy `AppState` sang model Slint qua `invoke_from_event_loop`; `refresh_all()` khi mở và khi cửa sổ được focus; `slint::Timer` 60s gọi `tick()`.
- [ ] **Step 6:** Chạy `cargo run -p evup-gui`, kiểm tra tay trên máy: thấy `stock-dev`, `stock-dev-oauth`, 3 context; chọn profile → `~/.config/evup-devops/env` đúng nội dung; chuyển context dev rồi trả lại `orbstack` (xác nhận bằng `kubectl config current-context`); prod hiện hộp xác nhận. Đo RSS bằng `ps -o rss= -p <pid>` và ghi lại con số.

### Task 7: Đóng gói `.app` cục bộ

**Files:** Create `xtask/{Cargo.toml,src/main.rs}`, `assets/Info.plist`, `.cargo/config.toml` (alias `xtask`)

- [ ] **Step 1: Test** `bundle_layout_is_correct` trong xtask: hàm `bundle(release_bin: &Path, out: &Path)` tạo `EvUp DevOps.app/Contents/{Info.plist,MacOS/evup-devops}` (binary có quyền thực thi, plist có `CFBundleExecutable=evup-devops`).
- [ ] **Step 2:** FAIL. **Step 3:** Implement; `cargo xtask bundle` chạy `cargo build --release -p evup-gui` rồi gọi `bundle`. Không ký.
- [ ] **Step 4:** `cargo test --workspace` PASS, `cargo xtask bundle` rồi `open "target/bundle/EvUp DevOps.app"` mở được.

## Self-review
- Spec coverage: profile list/select/env file (T2,T5,T6), check login & login (T3), kube context/EKS/PROD/xác nhận/profile↔context (T4,T6), check nền theo loại + focus + 60s (T5,T6), `.app` cục bộ (T7), cấu trúc mở rộng (T1, sidebar T6).
- Tên dùng nhất quán: `Profile`, `LoginStatus`, `Context`, `Controller`, `Paths`, `set_current_context`, `set_default_context`.

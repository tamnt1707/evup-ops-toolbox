# Ops Toolbox — thiết kế bản đầu

Ngày: 2026-12-17

## Ý định và lý do
App macOS native cho DevOps hằng ngày: gom các thao tác hay lặp (chọn AWS profile, kiểm tra đã đăng nhập chưa, đặt Kubernetes context mặc định) vào một cửa sổ nhẹ, thay vì gõ `export AWS_PROFILE`, `aws sts ...`, `kubectl config use-context ...`. Ưu tiên: ít RAM, mở nhanh, UI/UX dễ dùng.

## Mục tiêu (bản đầu)
1. **AWS profile**: liệt kê profile trong `~/.aws/config` (+ `~/.aws/credentials`), chọn một profile làm "profile đang dùng".
2. **Auto check login**: với mỗi profile, hiển thị trạng thái (đã đăng nhập / hết hạn / lỗi) bằng `aws sts get-caller-identity --profile X`; tự kiểm tra khi mở app và định kỳ; nút đăng nhập lại (`aws sso login` cho profile SSO, `aws login` cho profile có `login_session`).
3. **EKS context mặc định**: liệt kê context trong `~/.kube/config`, đánh dấu context EKS, đặt `current-context` (không dùng `kubectl`, sửa trực tiếp file bằng cách an toàn: ghi atomic, giữ nguyên phần còn lại).
4. Cấu trúc code mở rộng được: thêm tính năng = thêm crate + màn hình.

## Không phải mục tiêu
- Không quản lý tài nguyên AWS/K8s (pod, log, ECR...) ở bản này.
- Không hỗ trợ Windows/Linux (chỉ macOS, nhưng không cố tình khóa).
- Không tự lưu/đọc secret; app không bao giờ đọc nội dung key trong credentials, chỉ đọc tên profile.

## Phản mục tiêu
- Ngốn RAM kiểu Electron.
- Đổi context/profile sai chỗ gây nhầm môi trường prod. Nên context prod phải được đánh dấu rõ (nhãn đỏ) trong UI.

## Ràng buộc
- Rust (1.99), GUI bằng **Slint**; chạy native macOS (Apple Silicon là chính).
- Gọi `aws` CLI v2 bên ngoài (đã cài sẵn) thay vì nhúng AWS SDK, để nhẹ và hỗ trợ đủ kiểu đăng nhập.
- Máy hiện có: `stock-dev` (key), `stock-dev-oauth` (`login_session`); kube context `orbstack`, `pic-kabu-dev-eks`, `pic-kabu-prod-eks` (exec dùng `AWS_PROFILE`).

## Các hướng đã cân nhắc (GUI)
| Hướng | Ưu | Nhược |
|---|---|---|
| egui | toàn Rust, dễ code | giao diện "tự vẽ", khó đẹp chuẩn mac |
| **Slint (chọn)** | toàn Rust, UI khai báo riêng, nhẹ, đẹp | hệ sinh thái nhỏ hơn |
| Tauri | UI đẹp nhất | WebView, tốn RAM nhất |

Chọn Slint theo ưu tiên nhẹ + UI/UX tốt. (Người dùng đã chọn.)

## Cấu trúc (Cargo workspace)
```
ops-toolbox/
├─ Cargo.toml
├─ crates/
│  ├─ core/   # kiểu chung, lỗi, chạy lệnh ngoài (có timeout)
│  ├─ aws/    # parse profile, check login, login/refresh
│  ├─ k8s/    # parse kubeconfig, đặt current-context
│  ├─ app/    # state, command/event, ghép feature (không phụ thuộc UI)
│  └─ gui/    # binary chính, nối Slint với app
├─ ui/        # .slint, chia theo màn hình/component
├─ assets/    # icon, Info.plist
├─ xtask/     # đóng gói .app
└─ docs/superpowers/specs/
```
Quy tắc: `aws`, `k8s`, `app` không biết gì về Slint → test được không cần UI, đổi UI không viết lại logic. Việc chậm (gọi `aws`) chạy nền, UI không bị đơ.

## UI (phác thảo)
Cửa sổ nhỏ, sidebar trái chọn màn hình (AWS, Kubernetes), sau này thêm mục mới. Màn AWS: danh sách profile, mỗi dòng có chấm trạng thái, nút "Dùng"/"Đăng nhập". Màn Kubernetes: danh sách context, nhãn EKS/PROD, nút "Đặt mặc định".

## Quyết định của người dùng
- **Tác động của "Dùng profile"**: app ghi `~/.config/ops-toolbox/env` (`export AWS_PROFILE=<tên>`, ghi atomic) mỗi khi đổi profile. Người dùng tự thêm một dòng `source` vào `.zshrc`; app hiển thị dòng cần thêm và nút copy. Không sửa `~/.aws/config`. Không làm CLI riêng ở bản này.

- **Nút Xoá profile (thêm 2026-12-17)**: xoá cả section trong `~/.aws/config` lẫn `~/.aws/credentials` (kể cả access key), có hộp xác nhận cảnh báo profile phụ thuộc/kube context/profile đang chọn, sao lưu cả hai file sang `*.ops-bak` trước khi sửa. Đây là ngoại lệ duy nhất của quy tắc "không sửa `~/.aws/config`".

- **Tunnel (thêm 2026-12-17)**: màn "Tunnel" quản lý `kubectl port-forward` tới service/pod. Người dùng nhập tên, context (mặc định = context hiện tại), namespace, loại, tên tài nguyên, cổng local/đích và sửa lại được; cấu hình lưu ở `~/.config/ops-toolbox/tunnels.json`. Chỉ nghe trên `127.0.0.1`, cổng local từ 1024, kiểm tra trùng tên/cổng và cổng đang bận trước khi chạy. Tunnel chạy trong tiến trình của app và bị dừng khi thoát (nếu app bị kill đột ngột, `kubectl` con có thể còn sót).

## Các quyết định của mình (người dùng có thể sửa)
- **Nhận diện EKS**: context có exec gọi `aws eks get-token` hoặc cluster ARN dạng `arn:aws:eks:`. **Nhận diện PROD**: tên chứa `prod`/`production`, không phân biệt hoa thường. Đặt context PROD làm mặc định phải qua hộp xác nhận. Danh sách PROD tự cấu hình để sau.
- **Quan hệ profile ↔ context**: màn Kubernetes hiển thị profile mà context dùng (đọc `AWS_PROFILE` trong exec) kèm trạng thái đăng nhập của profile đó, và cảnh báo nếu hết hạn. `k8s` và `aws` độc lập; `app` ghép hai bên.
- **Kiểm tra login nền**: chỉ tự kiểm tra profile không tương tác (key, SSO, `login_session`). Profile `role_arn`/`mfa_serial`/`credential_process` chỉ kiểm tra khi người dùng bấm. Kiểm tra khi mở app, khi app được focus, và mỗi 60s cho profile đang chọn.
- **Đóng gói**: chỉ cần `.app` build cục bộ cho máy mình, không ký, không notarize, chưa có DMG hay launch-at-login.

## Để builder quyết (đánh dấu là lựa chọn của builder)
- Chu kỳ tự kiểm tra login (gợi ý 60s) và có kiểm tra khi app được focus.
- "Profile đang dùng" lưu ở đâu (gợi ý: file cấu hình riêng của app trong `~/Library/Application Support/`, không sửa `~/.aws/config`) và cách áp vào context EKS (profile dùng khi kubectl chạy do exec đã gắn `AWS_PROFILE` riêng).
- Icon menu bar có làm không (để sau).
- Thư viện: `serde`, `tokio`/thread nền, parse YAML kubeconfig (ví dụ `serde_yaml`-tương đương còn được bảo trì).

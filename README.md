# AI Usage Tray · Rust

Bản chuyển hoàn toàn từ `/home/kent/Project/ai-usage-tray` sang Rust. Không cần
Python, PyQt6, `uv` hay source dự án gốc để chạy. Cửa sổ dùng GTK4; ba biểu tượng
**CL / CX / GM** dùng StatusNotifier qua D-Bus, hoạt động trên KDE Plasma/Wayland
và các desktop Linux có hỗ trợ khay này. GNOME cần extension AppIndicator.

Hiển thị quota Claude, Codex, Google AI Pro/Gemini; token hôm nay trên máy; thời
điểm reset; nguồn, tuổi snapshot và lỗi đồng bộ. Đóng cửa sổ sẽ ẩn xuống khay.
Chuột trái mở bảng chi tiết; chuột phải mở menu quét, cấu hình, thử alarm và thoát.

## Build và chạy

Cần Rust/Cargo 1.89+ (edition 2024), GTK4 development
libraries, `pkg-config`, C toolchain và D-Bus. `Cargo.lock` khóa phiên bản thư viện;
kiểm thử hiện tại dùng Rust 1.100.0 trên Arch Linux.

```bash
# Arch Linux
sudo pacman -S --needed rust base-devel pkgconf gtk4

# Debian/Ubuntu: cài Rust qua rustup nếu Rust của distro quá cũ
sudo apt install build-essential pkg-config libgtk-4-dev

cd /home/kent/Project/rust-ai-usage-tray
cargo build --release --locked -j 2
./target/release/ai-usage-tray --show
```

Binary vẫn cần các thư viện GTK4 của hệ điều hành; đây không phải binary GUI
static dùng độc lập trên mọi distro. GTK4 4.0+ là đủ cho API được dùng.

```bash
./target/release/ai-usage-tray                  # Chạy trong khay
./target/release/ai-usage-tray --settings       # Mở cấu hình
./target/release/ai-usage-tray --once           # JSON, không cần display
./target/release/ai-usage-tray --once --offline # Chỉ log/bridge, không gọi mạng/CLI
./target/release/ai-usage-tray --show --screenshot /tmp/usage.png --quit-after 8
```

Có thể build riêng phần headless để bỏ dependency GTK4/khay:

```bash
cargo build --release --locked --no-default-features
./target/release/ai-usage-tray --once
```

`--offline` đọc log và statusLine bridge, không dùng cache quota trực tiếp làm dữ
liệu online. `--once` luôn trả cùng cấu trúc JSON với bản Python: `scanned_at`,
`interval_seconds`, `files`, `errors`, `providers`.

## Cài đặt bằng Rust

Thoát bản Python bằng menu khay trước khi chạy bản Rust. Nếu bản Python vẫn giữ
`app.lock`, bản Rust yêu cầu mở cửa sổ cũ và thoát để tránh hai ứng dụng dùng chung
credential/cache. Bản Rust cũng chỉ chạy một instance trên mỗi thư mục state;
lần gọi sau mở cửa sổ hoặc cấu hình của instance hiện tại.

```bash
# Xem những đường dẫn sẽ được ghi, chưa cài gì
./target/release/ai-usage-tray install --service --dry-run

# systemd user service, tự chạy khi đăng nhập desktop
./target/release/ai-usage-tray install --service --start

# Hoặc XDG autostart nếu chưa có service
./target/release/ai-usage-tray install --start

# Gỡ launcher, bridge, desktop entry, autostart/service; giữ dữ liệu
ai-usage-tray uninstall
```

Installer sao chép binary vào `~/.local/bin/ai-usage-tray`, tạo symlink Rust
`ai-usage-claude-bridge`, desktop entry và autostart/service. Không có shell wrapper
hay tiến trình Python. Sau khi cài, có thể di chuyển source; chạy lại installer sau
mỗi build mới để cập nhật binary. Nếu đã cài service, installer giữ chế độ service.

```bash
systemctl --user status ai-usage-tray.service
systemctl --user restart ai-usage-tray.service
systemctl --user stop ai-usage-tray.service
journalctl --user -u ai-usage-tray.service -f
```

Service gắn với `graphical-session.target`, restart khi lỗi, dừng khi logout. Lệnh
`install --service --start` nhập các biến display từ desktop hiện tại. Các biến
đường dẫn bên dưới và `PATH` được ghi vào unit lúc cài; cài lại nếu thay đổi chúng.
XDG autostart kế thừa môi trường desktop; log khi `install --start` nằm trong
`~/.local/state/ai-usage-tray/app.log`.

## Nguồn dữ liệu và chu kỳ

| Nhà cung cấp | Quota | Token hôm nay | Lịch lấy quota |
|---|---|---|---|
| Claude | statusLine của Claude Code và OAuth usage | `projects/**/*.jsonl` | Đọc statusLine mỗi lượt quét, gọi API sau 60 giây nếu cần |
| Codex | `account/rateLimits/read` từ app-server | `sessions/`, `archived_sessions/` | 5 giây |
| Gemini | `agy -p /usage --output-format json` | Gemini CLI JSON/JSONL và transcript Antigravity | 60 giây (và ngay sau mốc reset) |

Cần đăng nhập các CLI tương ứng: `claude auth login`, `codex login`, và Antigravity
CLI (`agy`). Codex/Antigravity cần nằm trong `PATH` hoặc `~/.local/bin`.
Ứng dụng chỉ đọc quota, không tạo phiên chat, không gửi prompt, không đọc cookie.
Quota của CLI không đồng nghĩa với mọi hạn mức chat trên website.

Worker quét log mỗi 5 giây, gọi ba nguồn quota song song, không chặn GUI. Codex
app-server được giữ và handshake một lần; yêu cầu lạ từ server được từ chối.
Timeout/crash sẽ thu hồi tiến trình và thử lại với backoff. Gemini có timeout
15 giây. Dữ liệu lỗi giữ snapshot gần nhất kèm thông báo, không thay bằng 0%.

Nếu máy hỗ trợ Bubblewrap (`bwrap`), tray chạy `agy /usage` với thư mục cấu hình
plugin/MCP tạm. Cấu hình và đăng nhập của phiên `agy` thường vẫn dùng được.
Tray gọi trực tiếp `agy /usage` khi thiếu Bubblewrap hoặc đường cô lập thất bại.

Claude gia hạn trước khi hết hạn 5 phút hoặc một lần sau HTTP 401. Dùng khóa thư
mục tương thích Claude Code, heartbeat 5 giây và xử lý lock cũ sau 60 giây. Kiểm
tra lại credential trước khi ghi để không ghi đè tài khoản vừa đổi; giữ metadata
và credential khác. Redirect HTTP bị từ chối; luôn kiểm tra chứng chỉ và hostname.
Khi kết nối trực tiếp thất bại ở TCP/TLS, thử địa chỉ DNS tiếp theo (tối đa ba địa
chỉ bổ sung), giữ hostname/SNI; không thử lại lỗi chứng chỉ hoặc request đã gửi.
Khi có proxy, dùng kết nối proxy và không chuyển sang kết nối trực tiếp.
HTTP 429 tôn trọng `Retry-After` dạng số hoặc HTTP date và lưu lịch chờ qua restart.
Quét tay không bỏ qua lịch chờ. Endpoint Claude kế thừa từ bản gốc và là giao thức
nội bộ của Claude Code, có thể thay đổi theo nhà cung cấp.
Khi statusLine có đủ hai hạn mức, mới hơn hoặc bằng cache API và dưới 60 giây tuổi,
tray dùng ngay số liệu đó. Trong lúc API trả 429, tray vẫn nhận cập nhật từ statusLine.

Token tính theo ngày/timezone trên máy. Bảng Claude tách input mới (gồm token ghi
cache), token đọc từ cache và output. Tổng ngày là tổng của ba phần này. Trong JSON,
`input` gồm cả cache đọc/ghi và `cache` là phần đọc từ cache. Claude deduplicate theo message ID, Codex
lấy delta counter cộng dồn theo session, Gemini gộp theo response ID giữa JSON và
JSONL. Input Gemini gồm tool; output gồm thoughts. Dòng JSONL chưa kết thúc bằng
newline được đọc ở lượt sau. Xóa, thay inode hoặc truncate log khiến bộ đọc tính
lại. Snapshot đầu Codex có thể chứa counter kế thừa; thống kê log này không dùng
thay hóa đơn.

## Cấu hình và alarm

Mở **Cấu hình** để bật/tắt phần trăm, nhãn CL/CX/GM, chọn **đã dùng / còn lại**,
**ngắn hạn / dài hạn**, màu từng nhà cung cấp và màu nền. Có bộ chọn màu, nhập
`#RRGGBB`, xem trước, khôi phục mặc định và lưu áp dụng ngay. Màu cũng áp dụng cho
thanh quota. Thiếu dữ liệu hiển thị `—`. Snapshot quá 2 phút được đánh dấu cũ.

Alarm reset chỉ áp dụng cửa sổ 300 phút đã có usage:

- Nhắc khi đến giờ dự kiến; nội dung nói rõ chưa xác nhận quota về 0%.
- Xác nhận reset chỉ khi snapshot mới sau mốc reset có usage bằng 0%.
- Mỗi loại báo một lần cho mỗi cửa sổ, có lưu trạng thái qua restart.
- Có thể tắt alarm, âm thanh hoặc lời nhắc theo lịch trong cấu hình.

Thông báo dùng dịch vụ notification của desktop. Âm thanh dùng
`canberra-gtk-play`, hoặc `paplay` với sound theme nếu có. Cài công cụ/phông âm
thanh của desktop để nghe tiếng; Do Not Disturb có thể ẩn thông báo.

Cấu hình mặc định:

```json
{
  "show_percent": true,
  "show_label": true,
  "percentage_mode": "used",
  "period": "primary",
  "colors": {"claude": "#df9a78", "codex": "#65d5ba", "gemini": "#8ab4f8"},
  "background_color": "#182231",
  "alarm_enabled": true,
  "alarm_sound": true,
  "alarm_on_schedule": true
}
```

## Tương thích dữ liệu bản Python

Giữ nguyên các đường dẫn mặc định, khóa JSON và biến môi trường:

| Biến | Mặc định / ý nghĩa |
|---|---|
| `CLAUDE_CONFIG_DIR` | `~/.claude` |
| `CODEX_HOME` | `~/.codex` |
| `GEMINI_CLI_HOME` | Thư mục cha của `.gemini`, mặc định `$HOME` |
| `XDG_CONFIG_HOME` | `~/.config`; config ở `ai-usage-tray/config.json` |
| `XDG_STATE_HOME` | `~/.local/state`; cache/alarm ở `ai-usage-tray/` |
| `XDG_DATA_HOME` | `~/.local/share`; desktop entry ở `applications/` |

Cache Claude (`claude-api-limits.json`, `claude-api-retry.json`), Codex
(`codex-api-limits.json`), Gemini (`gemini-api-limits.json`), statusLine
(`claude-limits.json`) và alarm (`reset-alarms.json`) tương thích dữ liệu cũ.
Các file JSON được ghi nguyên tử, quyền `0600`; không chứa prompt/bearer ngoại trừ
file credential chính thức của Claude Code khi gia hạn.

Installer chỉ thêm `statusLine` khi chưa có; giữ nguyên statusLine tự viết. Settings
cũ được sao lưu một lần vào `claude-settings.before-tray.json`. Bridge có thể gọi
bằng symlink đã cài hoặc `ai-usage-tray bridge`; đọc JSON stdin, chỉ lưu
`rate_limits` và thời điểm nhận. Khi nối vào statusLine riêng, đọc stdin một lần,
chuyển cùng dữ liệu cho cả bridge và chương trình statusLine cũ.

## Kiểm thử và cấu trúc

```bash
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
cargo test --no-default-features --locked
```

Tests dùng thư mục tạm, transport HTTP giả lập và CLI giả lập bằng shell; không
đọc/đổi credential thật hay gọi provider. Có kiểm tra cài/gỡ binary thật trong
HOME tạm. CI chạy cả GUI build và headless build.

| Module | Trách nhiệm |
|---|---|
| `src/logs.rs`, `model.rs` | Log tăng dần, dedup, token, snapshot |
| `src/providers/` | OAuth Claude, RPC Codex, Antigravity, vòng đời tiến trình |
| `src/alarms.rs` | State machine reset, lưu dấu chống báo lặp |
| `src/gui/` | GTK4, ba tray SNI, cấu hình, notification, single instance |
| `src/config.rs`, `paths.rs` | Cấu hình tương thích, XDG, ghi nguyên tử |
| `src/install.rs`, `bridge.rs` | Cài/gỡ native và statusLine |
| `tests/` | Hồi quy logic, provider, CLI và installer |

API thư viện khay đã đối chiếu với [ksni](https://docs.rs/ksni/0.3.7/ksni/),
GUI với [gtk4-rs](https://gtk-rs.org/gtk4-rs/stable/latest/docs/gtk4/).

### Kết quả kiểm tra chuyển đổi (26/11/2026)

- 41 bài kiểm thử qua ở cả build GUI và build headless; `cargo fmt` và Clippy với
  `-D warnings` qua.
- Đối chiếu hai bộ đọc trên cùng bản sao cố định của 90 file log: `tokens_today`,
  `last_event`, `limits`, `quota_error` của cả ba provider và số file giống nhau.
- `--once` online trên máy phát triển nhận snapshot mới từ cả Claude, Codex và
  Gemini, không có lỗi quota tại thời điểm kiểm tra.
- Smoke test desktop với `G_DEBUG=fatal-warnings`: ba dịch vụ SNI có ID đúng,
  instance thứ hai mở instance cũ, dashboard/cấu hình chụp được ảnh và thoát sạch.
  Ảnh kiểm tra nằm trong `target/smoke/dashboard.png` và `target/smoke/preferences.png`
  trên workspace này (không đưa vào Git).
- Installer cài/gỡ/reinstall trong HOME tạm đã được kiểm tra; chưa thay thế bản
  đang cài của người dùng. Không có bước kiểm tra nào sửa source Python gốc.

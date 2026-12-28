# Bàn giao DuckTune (27/12/2026)

**Mục tiêu:** App nghe nhạc native trên Windows (Rust + egui), nhẹ RAM/CPU, phản hồi nhanh, tìm và phát từ nhiều nguồn.

**Ràng buộc:** Không yêu cầu Spotify Premium (mã Spotify legacy được giữ lại nhưng không phải nguồn chính).

---

## 1. Hiện trạng kiến trúc & Nguồn nhạc

- **Nền tảng mặc định:** **Audius** (stream HTTP trực tiếp), **SoundCloud** (progressive HTTP hoặc `yt-dlp`), **YT Music / YouTube** (`yt-dlp` + `deno`).
- **Nguồn mở rộng (Giai đoạn D):**
  - **Jamendo** ([jamendo.rs](src/jamendo.rs)): Catalog Creative Commons, phát trực tiếp MP3, hỗ trợ tìm kiếm (`include=licenses+musicinfo`), bài liên quan, xử lý `401/403/429`, lưu `license` & `attribution` trên từng track. Cấu hình `jamendo_client_id` trong Cài đặt hoặc biến môi trường `DUCKTUNE_JAMENDO_CLIENT_ID`.
  - **Internet Archive** ([archive.rs](src/archive.rs)): Nguồn khám phá tùy chọn (tắt mặc định trong Cài đặt), tìm `mediatype:(audio)`, chọn định dạng audio tối ưu qua Metadata API, giữ `licenseurl`/`rights`.
  - **Provider registry** ([provider.rs](src/provider.rs)): Tập trung `ProviderCapabilities`, danh sách nguồn tìm kiếm đang bật (`search_sources`), và định dạng dòng `attribution_line()`.

---

## 2. Tiến độ đã hoàn thành (theo `check.md` & yêu cầu bổ sung)

### Giai đoạn A & B — Phát nhạc, Streaming, Diagnostics & Đề xuất
- **Phát YouTube ổn định & nhanh hơn ([stream.rs](src/stream.rs), [ytdlp.rs](src/ytdlp.rs), [engine.rs](src/engine.rs)):**
  - Ép `IpFamily::Ipv4Only` trong `stream.rs` khớp với `-4` của `yt-dlp`.
  - Tách `local_cancel` nội bộ của `HttpStream` khỏi `cancel` của engine để lỗi `HTTP 403` không làm hủy nhầm luồng fallback.
  - Khi `HttpStream` gặp `HTTP 403/410` trên YouTube, tự động chuyển sang **stream tăng dần qua `yt-dlp --load-info-json <file> -f <id> -o -`** (`HttpStream::open_command`): phát ngay sau ~256 KB đầu tiên, không đợi tải hết file và tự xóa file `.part` khi chuyển/dừng bài.
- **Xử lý SoundCloud khóa DRM ([websearch.rs](src/websearch.rs), [engine.rs](src/engine.rs)):**
  - Nhận diện bài SoundCloud bị khóa DRM (`policy` là `BLOCK`/`SNIP` hoặc toàn bộ `media.transcodings` là `*-encrypted-hls`).
  - Mặc định tạm ẩn khỏi Đề xuất và Tìm kiếm; có tùy chọn **"Hiện bài khóa DRM"** trong nút `Lọc` bên phải thanh tìm kiếm. Khi phát bài DRM (từ Tìm kiếm hoặc Favorites/History), tự động tìm bản thay thế khớp trên YT Music (`matched_audio`).
- **Hàng đợi thủ công, Tự động thêm & Pre-fetch/Pre-decode 2 pha ([queue.rs](src/queue.rs), [engine.rs](src/engine.rs)):**
  - Thêm thủ công (`Enqueue` / `PlayNext`) chèn vào vị trí bài tiếp theo và giữ đúng thứ tự nếu thêm nhiều bài liên tiếp; tự hủy prefetch cũ khi bài kế tiếp thay đổi.
  - **Pre-fetch / Pre-decode 2 pha:** Chỉ chạy tối đa 1 `ytdlp::resolve` sau khi bài hiện tại phát ≥ 4s, và chỉ mở stream + pre-decode tối đa 1 `BoxSource` trong 15s cuối bài.
  - **Tự động thêm (`AutoAppend`):** Khi hàng đợi còn ≤ 1 bài (`Repeat::Off`, `autoplay = true`), tự động nạp trước 6–8 bài liên quan, lọc trùng xuyên nền tảng (`same_title_key`), tránh lặp 25 bài gần nhất và loại bỏ bài bị block. Có nút **"Thêm tương tự"** trong Queue Drawer.
- **Hồ sơ sở thích cục bộ & Dislike/Block ([store.rs](src/store.rs), [recommend.rs](src/recommend.rs), [model.rs](src/model.rs)):**
  - Mở rộng `Track.genres` từ payload sẵn có của Audius, SoundCloud, Jamendo, Internet Archive và suy luận từ khóa cho YouTube.
  - `PreferenceProfile` (lưu trong `library.json`, giới hạn kích thước cố định): ghi nhận nghe ≥ 70% (`+1.0`), thả tim (`+2.0`), skip sớm < 20s (`-0.4`), và **Không thích / Ẩn bài này** (`Cmd::Dislike`) từ menu `⋯`.
  - Xếp hạng kết hợp `genres` + `PreferenceProfile`, đa dạng hóa tối đa 2 bài/nghệ sĩ ở đầu danh sách (`diversify_by_artist`), và cache Home Feed 20 phút.

### Giai đoạn C — Lyrics, Tìm kiếm & Giao diện
- **Lyrics LRCLIB ([lyrics.rs](src/lyrics.rs)):** Tích hợp trong `View::NowPlaying` (chế độ split hoặc compact), cache local 14 ngày (tối đa 400 file), parse LRC nâng cao, highlight & click-to-seek theo `position_ms`, tôn trọng `429 Retry-After`.
- **Trạng thái & Attribution trong Now Playing ([ui/pages.rs](src/ui/pages.rs)):** Hiển thị trạng thái luồng phát/lỗi và thông tin bản quyền (`license` / `attribution`) ở mọi kích thước cửa sổ; sửa `skeleton_cards` responsive xuống tối thiểu 1 cột.
- **Tìm kiếm & Cache tab ([ui/mod.rs](src/ui/mod.rs), [ui/pages.rs](src/ui/pages.rs)):**
  - Lọc chặt kết quả theo tab nguồn đang chọn (`self.search_all || t.source == self.source`).
  - Cache 10 từ khóa gần nhất (`search_cache`), đổi tab qua lại không fetch lại dữ liệu.
- **Diagnostics & Font Log ([ui/theme.rs](src/ui/theme.rs), [ui/pages.rs](src/ui/pages.rs)):**
  - Nạp `consola.ttf` + fallback `segoeui.ttf` cho `Monospace` để hiển thị tiếng Việt có dấu chuẩn trong Nhật ký chi tiết.
  - Hiển thị log bằng `TextEdit::multiline` chỉ đọc để bôi đen / `Ctrl+A` / `Ctrl+C` thuận tiện bên cạnh nút **Sao chép log**.

### Tối ưu CPU khi ẩn xuống khay & Sửa lỗi khởi động ẩn (`vendor/eframe`, [tray.rs](src/tray.rs), [ui/mod.rs](src/ui/mod.rs))
- **Khắc phục kẹt `ControlFlow::Poll` trong `eframe 0.33.3` trên Windows:**
  - Vendor `eframe-0.33.3` vào `vendor/eframe` và khai báo qua `[patch.crates-io]` trong [Cargo.toml](Cargo.toml).
  - Trong [vendor/eframe/src/native/run.rs](vendor/eframe/src/native/run.rs) (`check_redraw_requests`), khi `window.is_visible() == Some(false)`, không chuyển sang `ControlFlow::Poll` và không gọi `window.request_redraw()` (vì Windows không gửi `WM_PAINT` cho cửa sổ ẩn, gây busy-wait 100% 1 luồng CPU); thay vào đó chạy `run_ui_and_paint` đúng 1 lượt cho các yêu cầu repaint thực sự rồi trả về `ControlFlow::Wait`.
  - Trong [vendor/eframe/src/native/epi_integration.rs](vendor/eframe/src/native/epi_integration.rs), đặt `is_first_frame: native_options.viewport.visible != Some(false)` để không tự bật `window.set_visible(true)` ở frame đầu tiên khi bật `start_minimized` (tránh hiện cửa sổ đen khi khởi động ẩn).
- **Giảm đánh thức UI thread khi đang ẩn:**
  - Dùng cờ `ui_hidden: Arc<AtomicBool>` trong [ui/mod.rs](src/ui/mod.rs) để bỏ qua `request_repaint()` từ `engine` khi `hidden_to_tray == true`, đồng thời gọi `ctx.request_repaint()` khi nhận `TrayCmd::Show` để vẽ lại ngay giao diện.
  - Trong [tray.rs](src/tray.rs), lệnh `TogglePlay` và `Next` từ menu khay gửi thẳng vào `engine_tx` không đánh thức UI thread.

---

## 3. Kiểm chứng & Build mới nhất

- **Thư mục source:** `source/` (`DuckTune` v0.2.0, Rust edition 2024).
- **Binary phát hành:** `DuckTune.exe` ở thư mục gốc (đồng bộ từ `source/target/release/ducktune.exe`).
- **Kiểm thử tự động (`cargo test`):** **64 passed, 0 failed, 1 ignored** (`0.89s`; test `#[ignore]` là live YouTube recovery).
- **Đo kiểm CPU & RAM thực tế trên Windows (12 logical processors):**
  - **Trước khi tối ưu (ẩn xuống khay):** `8.2% – 8.53%` CPU (Main Thread busy-wait 100% 1 luồng), `143.7 MB` RAM.
  - **Sau khi tối ưu — Khi ẩn xuống khay (`Visible=False`):** **`0% – 0.07%` CPU** (Main Thread ở trạng thái `Wait (UserRequest)`), **`106.7 – 111.1 MB` RAM**.
  - **Sau khi tối ưu — Khi hoạt động bình thường (`Visible=True`, mở giao diện Trang chủ):** **`0.52%` CPU**, **`138.8 MB` RAM**.
- **Chẩn đoán / dữ liệu người dùng:** Lưu tại `%APPDATA%\DuckTune` (`settings.json`, `library.json`, `cache/`).

---

## 4. Việc có thể làm tiếp (nếu cần mở rộng)

1. Xác thực thực tế Jamendo end-to-end khi có `client_id` đã kích hoạt trên DevPortal.
2. Bổ sung UI xem/bỏ chặn danh sách bài đã `Dislike / Block` trong Cài đặt nếu cần quản lý thủ công.
3. Dọn các cảnh báo `dead_code` cũ (như `spotify.rs`, `ProviderCapabilities`, một số icon/widget chưa dùng) nếu muốn build sạch warning.

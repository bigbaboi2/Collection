# DuckTune — nguyên lý hoạt động và kiểm thử hiệu năng

> Mô tả kiến trúc hiện tại và số liệu DuckTune tốt nhất đã ghi nhận. Chưa có benchmark đối chứng độc lập với Chrome hoặc Spotify.

## Tổng quan

DuckTune là trình phát nhạc desktop native cho Windows, viết bằng Rust với giao diện egui/eframe. Ứng dụng không nhúng Chromium/Electron. Giao diện, điều khiển phát và xử lý audio được tách thành các phần riêng để việc tìm kiếm hoặc tải metadata không làm chặn phát nhạc.

## Cấu trúc và luồng hoạt động

```text
Người dùng / phím media / system tray
                 │ lệnh Cmd
                 ▼
       UI (egui) ───────► Playback Engine (thread riêng)
          │                        │
          │                        ├── Queue / trạng thái / lịch sử
          │                        ├── Provider: Audius, SoundCloud,
          │                        │   YouTube/YT Music, Archive (Jamendo hidden)
          │                        ├── Resolve URL / yt-dlp khi cần
          │                        ├── HTTP stream theo luồng, có hủy
          │                        └── Decoder + thiết bị âm thanh
          │
          ├── Settings và Library trên máy
          ├── tải ảnh / lyrics / tìm kiếm ở background
          └── cập nhật UI từ trạng thái dùng chung
```

### Từ thao tác đến âm thanh

1. UI gửi lệnh như phát, tạm dừng, seek hoặc thêm bài vào hàng đợi qua channel.
2. Playback Engine sở hữu hàng đợi và trạng thái phát trên thread riêng. Khi người dùng thu nhỏ cửa sổ, engine vẫn tiếp tục điều khiển bài đang phát.
3. Provider tìm metadata hoặc lấy thông tin stream. Với một số nguồn, DuckTune cần resolve URL bằng endpoint web hoặc `yt-dlp`; vì vậy thời gian mở bài có thể khác nhau theo nguồn.
4. Stream HTTP được đọc dần qua `HttpStream`, thay vì cần nạp toàn bộ bài vào RAM trước khi bắt đầu. Nếu đường stream chính gặp lỗi ở các trường hợp được hỗ trợ, engine có thể thử fallback.
5. `rodio` giải mã audio và gửi ra thiết bị âm thanh được chọn. Trạng thái, lỗi và một số mốc chẩn đoán được chuyển lại cho UI.

### Dữ liệu và nền tảng

- Cài đặt, thư viện, lịch sử và cache được lưu cục bộ trong `%APPDATA%\\DuckTune`.
- Tìm kiếm nhạc và stream vẫn cần Internet; local-first không có nghĩa là nghe offline hoàn toàn.
- `yt-dlp` và `Deno` được cài/cập nhật trong thư mục dữ liệu ứng dụng khi cần.
- Spotify là phần legacy trong mã nguồn, không được mô tả ở đây như một nguồn chính thức hiện hành. Jamendo hiện được giữ trong code để tương thích với bài cũ đã lưu, nhưng đang tạm ẩn khỏi tìm kiếm và giao diện cấu hình.
- Xem [`src/main.rs`](src/main.rs) để biết khởi tạo ứng dụng; [`src/ui/mod.rs`](src/ui/mod.rs) cho UI/tray; [`src/engine.rs`](src/engine.rs) cho playback; [`src/stream.rs`](src/stream.rs) cho HTTP streaming; [`src/provider.rs`](src/provider.rs) và các adapter nguồn như [`src/audius.rs`](src/audius.rs), [`src/websearch.rs`](src/websearch.rs), [`src/jamendo.rs`](src/jamendo.rs), [`src/archive.rs`](src/archive.rs); [`src/store.rs`](src/store.rs) cho dữ liệu cục bộ.

## Các trạng thái cửa sổ

- **Đang mở:** UI vẽ giao diện, hiển thị ảnh bìa và cập nhật trạng thái phát; engine làm việc độc lập trên thread của nó.
- **Minimized xuống taskbar:** cửa sổ vẫn còn, phát nhạc tiếp tục. Đây không đồng nghĩa với chế độ ẩn tray.
- **Ẩn xuống system tray:** nếu bật “đóng xuống khay”, đóng cửa sổ sẽ ẩn cửa sổ thay vì thoát ứng dụng. Phần UI bỏ qua layout, animation và xử lý ảnh; engine vẫn giữ playback, còn lệnh phát/tạm dừng/next từ tray vẫn được xử lý.
- **Khởi động minimized/ẩn:** có thể cấu hình khởi động ẩn; engine và UI được khởi tạo theo trạng thái này.

## Số liệu DuckTune tốt nhất hiện được ghi nhận

Theo ghi chú kiểm thử trong [`DuckTune-handoff.md`](DuckTune-handoff.md), trên máy Windows có 12 logical processors:

| Tình huống | CPU | RAM |
|---|---:|---:|
| Ẩn xuống system tray (`Visible=False`) | 0–0.07% | 106.7–111.1 MB |
| Giao diện Trang chủ đang mở (`Visible=True`) | 0.52% | 138.8 MB |

Đây là số liệu DuckTune được ghi nhận, không phải kết quả benchmark độc lập. Ghi chú hiện có chưa nêu đủ phiên bản build, thời gian lấy mẫu, trạng thái đang phát/idle, công cụ đo và các điều kiện khác để tái lập chính xác.

## So sánh với Chrome / Spotify

Chưa có phép đo đối chứng độc lập và cùng điều kiện giữa DuckTune, Chrome nghe nhạc và Spotify. Không kết luận ứng dụng nào nhẹ hơn hoặc nhanh hơn khi chưa chạy test.

Muốn so sánh công bằng, cần dùng cùng máy, cùng nguồn/bài và chất lượng audio, cùng trạng thái phát, thời lượng ổn định, phiên bản ứng dụng ghi rõ; đo riêng CPU, RAM và mức tăng/giảm sau khi mở, minimize taskbar và ẩn tray. Cần lặp lại mỗi tình huống vài lần, ghi công cụ đo và báo cả median/range. Chrome phải ghi rõ số tab/extension; Spotify cần ghi rõ desktop app hay web player.

## Checklist benchmark tiếp theo

- Ghi CPU/RAM idle khi app mới mở, chưa phát.
- Ghi khi phát liên tục cùng một bài trong thời gian cố định.
- Ghi sau khi minimize xuống taskbar và sau khi ẩn xuống tray; không nhập hai trạng thái làm một.
- Ghi thời gian từ thao tác phát đến khi có âm thanh, tách thời gian resolve, first byte và decoder-ready nếu có.
- Lặp lại cùng quy trình cho Chrome và Spotify, lưu phiên bản, cấu hình, nguồn bài, độ phân giải audio và trạng thái mạng.
- Công bố bảng số liệu thô và phương pháp đo trước khi đưa ra kết luận so sánh.

# DuckTune

DuckTune là ứng dụng nghe nhạc native cho Windows 10/11, viết bằng Rust. Ứng dụng giúp tìm, phát và quản lý nhạc từ nhiều nguồn trong một giao diện gọn nhẹ.

## Tính năng chính

- Tìm và phát nhạc từ YouTube, SoundCloud và Audius.
- Có thể bật Internet Archive để tìm thêm audio công khai; kho này có cả nhạc, podcast và các bản ghi âm.
- Lưu bài yêu thích, lịch sử nghe và playlist trên máy.
- Hàng đợi phát, đề xuất bài liên quan và phím tắt media.
- Không dùng Electron hay Chromium.

## Bắt đầu

Tải và chạy `DuckTune.exe`. Lần đầu mở ứng dụng, vào **Cài đặt** và chọn **Tải công cụ phát nhạc** để cài `yt-dlp` và `Deno`.

Có thể tìm bằng tên bài hát hoặc dán liên kết YouTube/SoundCloud. YouTube và SoundCloud có thể cần vài giây để chuẩn bị luồng phát; một số bài không phát được.

## Nguồn nhạc

Audius có thể dùng mà không cần đăng nhập. Tìm kiếm và phát cơ bản trên YouTube/SoundCloud cũng không cần đăng nhập; muốn xem thư viện cá nhân thì cần cấu hình thông tin ứng dụng tương ứng trong **Cài đặt**. Internet Archive là nguồn tùy chọn trong **Cài đặt**. Jamendo đang tạm ẩn trong khi kiểm tra quyền truy cập API.

## Cấu trúc và nguyên lý hoạt động

```text
Tìm nhạc ──► Chọn bài ──► Nguồn nhạc ──► Stream ──► Phát ra loa
    │                         │             │           ▲
    └── YouTube · SoundCloud · Audius       └─ Decoder ──┘
                              │
                  Internet Archive (tùy chọn)
                       yt-dlp khi cần

       UI  ◄──── điều khiển / trạng thái ────► Engine
        │                                      │
        └── Library · Favorites · History ─────┘
                    lưu trên máy
```

Các file chính:

- [`src/main.rs`](src/main.rs) — khởi động app.
- [`src/ui/mod.rs`](src/ui/mod.rs) và [`src/ui/pages.rs`](src/ui/pages.rs) — giao diện và các trang.
- [`src/engine.rs`](src/engine.rs), [`src/queue.rs`](src/queue.rs) — playback engine và hàng đợi.
- [`src/stream.rs`](src/stream.rs), [`src/audio.rs`](src/audio.rs) — streaming và thiết bị audio.
- [`src/provider.rs`](src/provider.rs), [`src/audius.rs`](src/audius.rs), [`src/websearch.rs`](src/websearch.rs), [`src/archive.rs`](src/archive.rs) — định nghĩa provider và tích hợp nguồn. Jamendo đang tạm ẩn; mã tương thích cũ còn ở [`src/jamendo.rs`](src/jamendo.rs).
- [`src/store.rs`](src/store.rs) — cài đặt, thư viện và dữ liệu lưu cục bộ.
- [`src/recommend.rs`](src/recommend.rs), [`src/lyrics.rs`](src/lyrics.rs) — đề xuất và lời bài hát.

## Hiệu năng đã ghi nhận

Trên máy Windows có 12 logical processors, số liệu tốt nhất hiện được ghi nhận:

| Tình huống | CPU | RAM |
|---|---:|---:|
| Ẩn xuống system tray | 0–0.07% | 106.7–111.1 MB |
| Trang chủ đang mở | 0.52% | 138.8 MB |

Đây là số liệu của DuckTune, chưa phải benchmark đối chứng độc lập. Chưa có dữ liệu so sánh công bằng với Chrome hoặc Spotify. Xem [chi tiết kiến trúc và phương pháp benchmark](DuckTune-architecture-and-benchmarks.md) và [ghi chú build/kiểm thử](DuckTune-handoff.md).

## Tự build

Cài Rust rồi chạy:

```sh
cargo build --release
cargo test
```

DuckTune là dự án đang phát triển; khả năng phát tùy thuộc nguồn nhạc và có thể thay đổi theo dịch vụ.
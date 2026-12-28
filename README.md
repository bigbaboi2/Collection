# DuckTune

DuckTune là ứng dụng nghe nhạc native cho Windows 10/11, viết bằng Rust. Ứng dụng giúp tìm, phát và quản lý nhạc từ nhiều nguồn trong một giao diện gọn nhẹ.

## Tính năng chính

- Tìm và phát nhạc từ YouTube, SoundCloud và Audius.
- Lưu bài yêu thích, lịch sử nghe và playlist trên máy.
- Hàng đợi phát, đề xuất bài liên quan và phím tắt media.
- Không dùng Electron hay Chromium.

## Bắt đầu

Tải và chạy `DuckTune.exe`. Lần đầu mở ứng dụng, vào **Cài đặt** và chọn **Tải công cụ phát nhạc** để cài `yt-dlp` và `Deno`.

Có thể tìm bằng tên bài hát hoặc dán liên kết YouTube/SoundCloud. YouTube và SoundCloud có thể cần vài giây để chuẩn bị luồng phát; một số bài không phát được.

## Nguồn nhạc

Audius có thể dùng mà không cần đăng nhập. Tìm kiếm và phát cơ bản trên YouTube/SoundCloud cũng không cần đăng nhập; muốn xem thư viện cá nhân thì cần cấu hình thông tin ứng dụng tương ứng trong **Cài đặt**.

## Tự build

Cài Rust rồi chạy:

```sh
cargo build --release
cargo test
```

DuckTune là dự án đang phát triển; khả năng phát tùy thuộc nguồn nhạc và có thể thay đổi theo dịch vụ.
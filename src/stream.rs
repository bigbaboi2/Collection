//! Seekable HTTP audio: a background thread downloads into a temp file while the
//! decoder reads from it, so RAM stays flat and playback starts early.
use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CHUNK: u64 = 512 * 1024;
const READ_AHEAD: usize = 64 * 1024;
const MAX_ERRORS: u32 = 4;

pub type FirstByteHook = Box<dyn FnOnce() + Send>;

#[derive(Clone)]
pub(crate) struct StreamConfig {
    /// Time allowed to receive the body of a single range response.
    pub body_timeout: Duration,
    /// Time allowed to receive response headers.
    pub response_timeout: Duration,
    /// Base delay for the exponential retry backoff.
    pub retry_base: Duration,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            body_timeout: Duration::from_secs(30),
            response_timeout: Duration::from_secs(5),
            retry_base: Duration::from_millis(500),
        }
    }
}

#[derive(Default)]
struct Progress {
    done: u64,
    total: u64,
    failed: bool,
    finished: bool,
    content_type: String,
    /// Last problem seen by the download worker (status, parse or I/O error).
    error: Option<String>,
}

struct Shared {
    progress: Mutex<Progress>,
    ready: Condvar,
    cancel: Arc<AtomicBool>,
    local_cancel: AtomicBool,
}

impl Shared {
    fn canceled(&self) -> bool {
        self.local_cancel.load(Ordering::Relaxed) || self.cancel.load(Ordering::Relaxed)
    }
}

pub struct HttpStream {
    file: File,
    path: PathBuf,
    pos: u64,
    pub len: u64,
    pub content_type: String,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

fn agent(body_timeout: Option<Duration>, response_timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .ip_family(ureq::config::IpFamily::Ipv4Only)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(response_timeout))
        .timeout_recv_body(body_timeout)
        .build()
        .into()
}

fn parse_content_range(h: &str) -> Option<(u64, u64, u64)> {
    let h = h.trim();
    let (unit, rest) = h.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((
        start.trim().parse().ok()?,
        end.trim().parse().ok()?,
        total.trim().parse().ok()?,
    ))
}

fn content_length(r: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    r.headers()
        .get("content-length")
        .and_then(|h| h.to_str().ok())
        .and_then(|n| n.parse::<u64>().ok())
}

fn header_str(r: &ureq::http::Response<ureq::Body>, name: &str) -> String {
    r.headers()
        .get(name)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn mark_failed(shared: &Shared) {
    mark_failed_with(shared, None);
}

fn mark_failed_with(shared: &Shared, error: Option<String>) {
    let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
    p.failed = true;
    if let Some(e) = error {
        p.error = Some(e);
    }
    shared.ready.notify_all();
}

fn sleep_cancelable(shared: &Shared, total: Duration) -> bool {
    let start = Instant::now();
    loop {
        if shared.canceled() {
            return false;
        }
        let elapsed = start.elapsed();
        let Some(left) = total.checked_sub(elapsed) else {
            return true;
        };
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(25)));
    }
}

impl HttpStream {
    #[allow(dead_code)]
    pub fn open(
        url: String,
        headers: Vec<(String, String)>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self> {
        Self::open_with(url, headers, cancel, None)
    }

    pub fn open_with_hook(
        url: String,
        headers: Vec<(String, String)>,
        cancel: Arc<AtomicBool>,
        hook: Option<FirstByteHook>,
    ) -> Result<Self> {
        Self::open_with(url, headers, cancel, hook)
    }

    fn open_with(
        url: String,
        headers: Vec<(String, String)>,
        cancel: Arc<AtomicBool>,
        hook: Option<FirstByteHook>,
    ) -> Result<Self> {
        Self::open_config(url, headers, cancel, hook, StreamConfig::default())
    }

    fn open_config(
        url: String,
        headers: Vec<(String, String)>,
        cancel: Arc<AtomicBool>,
        hook: Option<FirstByteHook>,
        config: StreamConfig,
    ) -> Result<Self> {
        let path = next_part_path();
        let writer = File::create(&path).context("Không tạo được file stream tạm")?;
        let shared = Arc::new(Shared {
            progress: Mutex::new(Progress::default()),
            ready: Condvar::new(),
            cancel: cancel.clone(),
            local_cancel: AtomicBool::new(false),
        });

        let shared_bg = shared.clone();
        let worker = std::thread::spawn(move || {
            run_downloader(url, headers, writer, shared_bg, hook, config);
        });

        // Wait until we know the total length or the download finishes/fails.
        let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
        while p.total == 0 && !p.failed && !p.finished {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            p = shared
                .ready
                .wait_timeout(p, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let canceled = cancel.load(Ordering::Relaxed);
        if p.failed || canceled || (p.total == 0 && !p.finished) {
            let reason = p.error.clone();
            drop(p);
            shared.local_cancel.store(true, Ordering::Relaxed);
            let _ = worker.join();
            let _ = std::fs::remove_file(&path);
            if canceled && !shared.progress.lock().map(|p| p.failed).unwrap_or(true) {
                bail!("Đã hủy luồng âm thanh");
            }
            match reason {
                Some(e) => bail!("Luồng âm thanh thất bại: {e}"),
                None => bail!("Luồng âm thanh thất bại"),
            }
        }
        let len = if p.total > 0 { p.total } else { p.done };
        let content_type = p.content_type.clone();
        drop(p);

        let file = File::open(&path).context("Không mở được file stream tạm")?;
        Ok(Self {
            file,
            path,
            pos: 0,
            len,
            content_type,
            shared,
            worker: Some(worker),
        })
    }

    /// Stream audio incrementally from a child process's stdout (`-o -`) into
    /// a temporary `.part` file that is removed when dropped.
    pub fn open_command(
        mut cmd: std::process::Command,
        known_len: u64,
        cancel: Arc<AtomicBool>,
        hook: Option<FirstByteHook>,
    ) -> Result<Self> {
        const PREBUFFER: u64 = 256 * 1024;
        if cancel.load(Ordering::Relaxed) {
            bail!("Đã hủy luồng âm thanh");
        }
        let path = next_part_path();
        let writer = File::create(&path).context("Không tạo được file stream tạm")?;
        let mut child = cmd
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .context("Không chạy được tiến trình stream")?;
        let shared = Arc::new(Shared {
            progress: Mutex::new(Progress {
                total: known_len,
                ..Default::default()
            }),
            ready: Condvar::new(),
            cancel: cancel.clone(),
            local_cancel: AtomicBool::new(false),
        });
        let shared_bg = shared.clone();
        let worker = std::thread::spawn(move || {
            run_process_downloader(&mut child, writer, shared_bg, hook);
        });

        let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
        while !p.failed && !p.finished && !(known_len > 0 && p.done >= PREBUFFER) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            p = shared
                .ready
                .wait_timeout(p, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let canceled = cancel.load(Ordering::Relaxed);
        let ready = !p.failed && !canceled && (p.finished || (known_len > 0 && p.done >= PREBUFFER));
        if !ready {
            let reason = p.error.clone();
            drop(p);
            shared.local_cancel.store(true, Ordering::Relaxed);
            let _ = worker.join();
            let _ = std::fs::remove_file(&path);
            if canceled && !shared.progress.lock().map(|p| p.failed).unwrap_or(true) {
                bail!("Đã hủy luồng âm thanh");
            }
            match reason {
                Some(e) => bail!("Luồng tiến trình thất bại: {e}"),
                None => bail!("Luồng tiến trình thất bại"),
            }
        }
        let len = if known_len > 0 { known_len } else { p.done };
        drop(p);
        let file = File::open(&path).context("Không mở được file stream tạm")?;
        Ok(Self {
            file,
            path,
            pos: 0,
            len,
            content_type: String::new(),
            shared,
            worker: Some(worker),
        })
    }
}

fn next_part_path() -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    crate::store::cache_dir().join(format!(
        "stream-{}-{}.part",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

fn run_process_downloader(
    child: &mut std::process::Child,
    mut writer: File,
    shared: Arc<Shared>,
    mut hook: Option<FirstByteHook>,
) {
    let pid = child.id();
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        mark_failed(&shared);
        return;
    };
    let stderr_handle = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        })
    });

    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(16);
    let reader_handle = std::thread::spawn(move || {
        let mut buf = [0u8; READ_AHEAD];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut done: u64 = 0;
    loop {
        if shared.canceled() {
            crate::ytdlp::kill_process_tree(pid);
            let _ = child.kill();
            let _ = child.wait();
            drop(rx);
            let _ = reader_handle.join();
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            mark_failed(&shared);
            return;
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => {
                if let Some(h) = hook.take() {
                    h();
                }
                if writer.write_all(&chunk).is_err() {
                    crate::ytdlp::kill_process_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    mark_failed(&shared);
                    return;
                }
                done += chunk.len() as u64;
                let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
                p.done = done;
                shared.ready.notify_all();
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let status = child.wait();
    let _ = reader_handle.join();
    let err_txt = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if done == 0 || !status.is_ok_and(|s| s.success()) && done < 64 * 1024 {
        let msg = err_txt
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(str::to_string);
        mark_failed_with(&shared, msg);
        return;
    }
    let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
    p.done = done;
    if p.total == 0 {
        p.total = done;
    }
    p.finished = true;
    shared.ready.notify_all();
}

fn run_downloader(
    url: String,
    headers: Vec<(String, String)>,
    mut writer: File,
    shared: Arc<Shared>,
    mut hook: Option<FirstByteHook>,
    config: StreamConfig,
) {
    let mut done: u64 = 0;
    let mut total: u64 = 0;
    let mut first = true;
    let mut errors: u32 = 0;
    let mut full_body = false;
    // Range responses are bounded in size, so they can carry a body timeout.
    // A full-body (200) response may be a whole song and must not be cut off.
    let mut timed_body = true;

    let retry_wait = |errors: u32| {
        let base = config.retry_base.saturating_mul(errors);
        sleep_cancelable(&shared, base)
    };

    loop {
        if shared.canceled() {
            mark_failed(&shared);
            return;
        }
        if !first && total > 0 && done >= total {
            let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
            p.done = done;
            p.finished = true;
            shared.ready.notify_all();
            return;
        }

        // Build request.
        let mut req = agent(
            timed_body.then_some(config.body_timeout),
            config.response_timeout,
        )
        .get(&url);
        for (k, v) in &headers {
            if !k.eq_ignore_ascii_case("accept-encoding") {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        req = req.header("Accept-Encoding", "identity");
        let range_header = if total > 0 {
            format!(
                "bytes={}-{}",
                done,
                (done + CHUNK - 1).min(total.saturating_sub(1))
            )
        } else {
            format!("bytes={}-{}", done, done + CHUNK - 1)
        };
        req = req.header("Range", range_header);

        let mut r = match req.call() {
            Ok(r) => r,
            Err(e) => {
                errors += 1;
                if errors >= MAX_ERRORS || !retry_wait(errors) {
                    mark_failed_with(&shared, Some(format!("yêu cầu mạng: {e}")));
                    return;
                }
                continue;
            }
        };

        let status = r.status().as_u16();
        let ct = header_str(&r, "content-type");
        // Number of bytes this response body must contain (206 only).
        let mut expected_chunk: Option<u64> = None;

        if first {
            match status {
                206 => {
                    let cr = header_str(&r, "content-range");
                    match parse_content_range(&cr) {
                        Some((start, end, t))
                            if t > 0 && start == 0 && end >= start && end + 1 <= t =>
                        {
                            total = t;
                            expected_chunk = Some(end - start + 1);
                        }
                        _ => {
                            mark_failed_with(
                                &shared,
                                Some(format!("Content-Range không hợp lệ: “{cr}”")),
                            );
                            return;
                        }
                    }
                }
                200 => {
                    if timed_body {
                        // We asked with a body timeout; restart without Range so a
                        // whole-song response is not cut off by that budget.
                        timed_body = false;
                        continue;
                    }
                    if let Some(cl) = content_length(&r) {
                        if cl == 0 {
                            mark_failed_with(&shared, Some("HTTP 200 rỗng".to_string()));
                            return;
                        }
                        total = cl;
                    } else {
                        // Unknown length: EOF marks the end of the response.
                        total = 0;
                    }
                    full_body = true;
                }
                _ => {
                    mark_failed_with(&shared, Some(format!("HTTP {status}")));
                    return;
                }
            }

            {
                let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
                p.total = total;
                p.content_type = ct.clone();
                shared.ready.notify_all();
            }
            first = false;
        } else {
            match status {
                206 => {
                    let cr = header_str(&r, "content-range");
                    match parse_content_range(&cr) {
                        Some((start, end, t))
                            if start == done
                                && t > 0
                                && (total == 0 || t == total)
                                && end >= start
                                && end + 1 <= t =>
                        {
                            if total == 0 {
                                total = t;
                                let mut p =
                                    shared.progress.lock().unwrap_or_else(|e| e.into_inner());
                                p.total = total;
                                shared.ready.notify_all();
                            }
                            expected_chunk = Some(end - start + 1);
                        }
                        _ => {
                            mark_failed_with(
                                &shared,
                                Some(format!("Content-Range lệch ở byte {done}: “{cr}”")),
                            );
                            return;
                        }
                    }
                }
                200 => {
                    if timed_body {
                        timed_body = false;
                        continue;
                    }
                    full_body = true;
                    if let Some(cl) = content_length(&r) {
                        if cl > 0 && total == 0 {
                            total = cl;
                            let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
                            p.total = total;
                            shared.ready.notify_all();
                        }
                    }
                }
                _ => {
                    // Error status on a later chunk: stop instead of handing
                    // partial data to the decoder as if it were complete.
                    mark_failed_with(&shared, Some(format!("HTTP {status} ở byte {done}")));
                    return;
                }
            }
        }

        if full_body {
            let mut buf = vec![0u8; READ_AHEAD];
            // Bytes seen in this response body. A retry can start again from
            // byte 0, so the prefix already downloaded must be skipped.
            let mut body_done: u64 = 0;
            let mut body_error = false;
            loop {
                if shared.canceled() {
                    mark_failed(&shared);
                    return;
                }
                match r.body_mut().as_reader().read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Some(h) = hook.take() {
                            h();
                        }
                        let start = body_done;
                        body_done += n as u64;
                        let skip = if start >= done {
                            0
                        } else {
                            ((done - start).min(n as u64)) as usize
                        };
                        if skip >= n {
                            continue;
                        }
                        let chunk = &buf[skip..n];
                        if writer.write_all(chunk).is_err() {
                            mark_failed(&shared);
                            return;
                        }
                        done += chunk.len() as u64;
                        let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
                        p.done = done;
                        shared.ready.notify_all();
                    }
                    Err(e) => {
                        body_error = true;
                        let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
                        p.error = Some(format!("đọc body ở byte {done}: {e}"));
                        break;
                    }
                }
            }
            drop(r);
            if shared.canceled() {
                mark_failed(&shared);
                return;
            }
            if body_error || (total > 0 && done < total) {
                errors += 1;
                if errors >= MAX_ERRORS || !retry_wait(errors) {
                    let reason = if total > 0 && done < total {
                        Some(format!("thiếu dữ liệu: {done}/{total} byte"))
                    } else {
                        None
                    };
                    mark_failed_with(&shared, reason);
                    return;
                }
                // Retry: the next request starts at `done` (or restarts the
                // full body and skips the bytes we already have).
                continue;
            }
            if total == 0 {
                total = done;
            }
            let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
            p.done = done;
            p.total = total;
            p.finished = true;
            shared.ready.notify_all();
            return;
        }

        // 206 chunk path: read exactly the body announced by Content-Range.
        let Some(expected) = expected_chunk else {
            mark_failed(&shared);
            return;
        };
        let response_cl = content_length(&r);
        let want = expected.min(CHUNK);
        let mut body: Vec<u8> = Vec::with_capacity(want as usize);
        let mut read_error = false;
        {
            let mut buf = [0u8; READ_AHEAD];
            let mut reader = r.body_mut().as_reader().take(want);
            loop {
                if shared.canceled() {
                    mark_failed(&shared);
                    return;
                }
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Some(h) = hook.take() {
                            h();
                        }
                        body.extend_from_slice(&buf[..n]);
                    }
                    Err(_) => {
                        read_error = true;
                        break;
                    }
                }
            }
        }
        drop(r);
        if shared.canceled() {
            mark_failed(&shared);
            return;
        }
        // A Content-Length that disagrees with Content-Range is also invalid,
        // even when the byte count itself matches the range length.
        let cl_matches = response_cl.is_none_or(|cl| cl == want);
        if read_error || body.len() as u64 != want || !cl_matches {
            let reason = format!(
                "range {done}: nhận {} byte, Content-Range cần {want}, Content-Length {:?}",
                body.len(),
                response_cl
            );
            errors += 1;
            if errors >= MAX_ERRORS || !retry_wait(errors) {
                mark_failed_with(&shared, Some(reason));
                return;
            }
            let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
            p.error = Some(reason);
            drop(p);
            continue;
        }
        if body.is_empty() {
            mark_failed(&shared);
            return;
        }
        if writer.write_all(&body).is_err() {
            mark_failed(&shared);
            return;
        }
        done += body.len() as u64;
        errors = 0;
        {
            let mut p = shared.progress.lock().unwrap_or_else(|e| e.into_inner());
            p.done = done;
            if total > 0 && done >= total {
                p.finished = true;
            }
            shared.ready.notify_all();
        }
    }
}

impl Read for HttpStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let start = Instant::now();
        let mut p = self
            .shared
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while p.done <= self.pos {
            if p.failed || self.shared.canceled() {
                return Err(io::Error::other("stream stopped"));
            }
            if p.finished {
                if self.pos >= self.len {
                    return Ok(0);
                }
                return Err(io::Error::other("stream incomplete"));
            }
            if start.elapsed() > Duration::from_secs(30) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "stream timeout"));
            }
            p = self
                .shared
                .ready
                .wait_timeout(p, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let n = buf
            .len()
            .min((p.done - self.pos) as usize)
            .min((self.len - self.pos) as usize);
        drop(p);
        if n == 0 {
            return Ok(0);
        }
        self.file.seek(SeekFrom::Start(self.pos))?;
        let n = self.file.read(&mut buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for HttpStream {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(n) => self.len as i64 + n,
            SeekFrom::Current(n) => self.pos as i64 + n,
        };
        self.pos =
            u64::try_from(target).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

impl Drop for HttpStream {
    fn drop(&mut self) {
        self.shared.local_cancel.store(true, Ordering::Relaxed);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn fast() -> StreamConfig {
        StreamConfig {
            body_timeout: Duration::from_millis(250),
            response_timeout: Duration::from_secs(2),
            retry_base: Duration::from_millis(10),
        }
    }

    fn patterns(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }

    /// Read request headers and return the parsed `Range` start/end if present.
    fn read_head(r: &mut BufReader<std::net::TcpStream>) -> (Option<usize>, usize) {
        let mut line = String::new();
        let mut range: Option<usize> = None;
        let mut end: usize = 0;
        while r.read_line(&mut line).unwrap() > 2 {
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                if let Some((a, b)) = v.trim().split_once('-') {
                    range = a.parse().ok();
                    end = b.parse().unwrap_or(0);
                }
            }
            line.clear();
        }
        (range, end)
    }

    fn serve(data: Vec<u8>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (range, end) = read_head(&mut r);
                if data.is_empty() {
                    let head = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(head.as_bytes());
                    continue;
                }
                if let Some(from) = range {
                    let to = end.min(data.len().saturating_sub(1));
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len(),
                        to - from + 1
                    );
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(&data[from..=to]);
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(&data);
                }
            }
        });
        url
    }

    #[test]
    fn reads_and_seeks_across_chunks() {
        let data = patterns((3 * CHUNK + 77) as usize);
        let mut s = HttpStream::open(serve(data.clone()), vec![], Arc::default()).unwrap();
        assert_eq!(s.len, data.len() as u64);
        let mut tail = [0u8; 10];
        s.seek(SeekFrom::End(-10)).unwrap();
        s.read_exact(&mut tail).unwrap();
        assert_eq!(&tail[..], &data[data.len() - 10..]);
        s.seek(SeekFrom::Start(0)).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        assert_eq!(all, data);
    }

    #[test]
    fn cancel_unblocks_reader() {
        let cancel = Arc::new(AtomicBool::new(false));
        let data = vec![1u8; 2 * CHUNK as usize];
        let mut s = HttpStream::open(serve(data), vec![], cancel.clone()).unwrap();
        cancel.store(true, Ordering::Relaxed);
        s.seek(SeekFrom::Start(s.len - 1)).unwrap();
        assert!(s.read(&mut [0u8; 8]).is_err());
    }

    #[test]
    fn cancel_before_first_request_skips_network() {
        let hits = Arc::new(AtomicU64::new(0));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        let hits_bg = hits.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                hits_bg.fetch_add(1, Ordering::Relaxed);
                drop(s);
            }
        });
        let cancel = Arc::new(AtomicBool::new(true));
        let started = Instant::now();
        assert!(HttpStream::open_config(url, vec![], cancel, None, fast()).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(hits.load(Ordering::Relaxed), 0, "no request should be sent");
    }

    #[test]
    fn cancel_mid_download_ends_worker_quickly() {
        let cancel = Arc::new(AtomicBool::new(false));
        let total = 4 * CHUNK;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (range, end) = read_head(&mut r);
                let from = range.unwrap_or(0);
                let to = if range.is_some() {
                    end.min((total - 1) as usize)
                } else {
                    (total - 1) as usize
                };
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    to - from + 1
                );
                let _ = s.write_all(head.as_bytes());
                // Trickle the body so the worker repeatedly checks cancel.
                let chunk = vec![7u8; 4096];
                for _ in 0..64 {
                    if s.write_all(&chunk).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        let mut s = HttpStream::open_config(url, vec![], cancel.clone(), None, fast()).unwrap();
        let started = Instant::now();
        cancel.store(true, Ordering::Relaxed);
        s.seek(SeekFrom::End(-1)).unwrap();
        assert!(s.read(&mut [0u8; 8]).is_err());
        drop(s);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "drop took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn reads_full_response_when_range_ignored() {
        let data = patterns(100_000);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        let data2 = data.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let _ = read_head(&mut r);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data2.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&data2);
            }
        });
        let mut s = HttpStream::open(url, vec![], Arc::default()).unwrap();
        assert_eq!(s.len, data.len() as u64);
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        assert_eq!(all, data);
    }

    fn fail_status(status: u16) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let _ = read_head(&mut r);
                let head = format!("HTTP/1.1 {status} X\r\nConnection: close\r\n\r\n");
                let _ = s.write_all(head.as_bytes());
            }
        });
        url
    }

    #[test]
    fn rejects_error_status() {
        for status in [403u16, 404, 416] {
            assert!(
                HttpStream::open_config(fail_status(status), vec![], Arc::default(), None, fast())
                    .is_err()
            );
        }
    }

    #[test]
    fn noise_responses() {
        let data = vec![1u8; 1000];
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let _ = read_head(&mut r);
                // Wrong total in Content-Range.
                let head = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-99/500\r\nContent-Length: 100\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&data[..100]);
            }
        });
        let mut s = HttpStream::open_config(url, vec![], Arc::default(), None, fast()).unwrap();
        let mut buf = Vec::new();
        assert!(s.read_to_end(&mut buf).is_err());
    }

    #[test]
    fn rejects_short_content_length() {
        let data = vec![1u8; 1000];
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let _ = read_head(&mut r);
                let head = "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&data[..100]);
            }
        });
        let mut s = HttpStream::open_config(url, vec![], Arc::default(), None, fast()).unwrap();
        let mut buf = Vec::new();
        assert!(s.read_to_end(&mut buf).is_err());
    }

    #[test]
    fn reads_large_chunked_without_content_length() {
        let data = patterns(300_000);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        let data2 = data.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let _ = read_head(&mut r);
                let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(head.as_bytes());
                // Write in pieces larger than READ_AHEAD in total.
                for piece in data2.chunks(32 * 1024) {
                    if s.write_all(piece).is_err() {
                        break;
                    }
                }
            }
        });
        let mut s = HttpStream::open_config(url, vec![], Arc::default(), None, fast()).unwrap();
        assert_eq!(s.len, data.len() as u64);
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        assert_eq!(all.len(), data.len());
        assert_eq!(all, data);
    }

    #[test]
    fn rejects_chunk_body_shorter_than_content_range() {
        let data = vec![1u8; 100];
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let _ = read_head(&mut r);
                // Range promises 200 bytes, no Content-Length, but only 100 sent.
                let head = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-199/1000\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&data);
            }
        });
        let mut s = HttpStream::open_config(url, vec![], Arc::default(), None, fast()).unwrap();
        assert_eq!(s.len, 1000);
        let mut all = Vec::new();
        assert!(s.read_to_end(&mut all).is_err());
    }

    #[test]
    fn rejects_error_status_on_next_chunk() {
        let data = patterns(200);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        let data2 = data.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (range, _) = read_head(&mut r);
                if range.unwrap_or(0) == 0 {
                    let head = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-99/200\r\nContent-Length: 100\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(&data2[..100]);
                } else {
                    let head = "HTTP/1.1 500 X\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(head.as_bytes());
                }
            }
        });
        let mut s = HttpStream::open_config(url, vec![], Arc::default(), None, fast()).unwrap();
        let mut all = Vec::new();
        assert!(s.read_to_end(&mut all).is_err());
    }

    #[test]
    fn retries_body_read_error_and_completes() {
        let data = patterns(200);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        let data2 = data.clone();
        let attempts = Arc::new(AtomicU64::new(0));
        let attempts_bg = attempts.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (range, end) = read_head(&mut r);
                let n = attempts_bg.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    // Promise 200 bytes, send only 50, then close the socket.
                    let head = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-199/200\r\nContent-Length: 200\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(&data2[..50]);
                } else {
                    let from = range.unwrap_or(0);
                    let to = end.min(data2.len() - 1);
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data2.len(),
                        to - from + 1
                    );
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(&data2[from..=to]);
                }
            }
        });
        let mut s = HttpStream::open_config(url, vec![], Arc::default(), None, fast()).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        assert_eq!(all, data);
        assert!(attempts.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn times_out_body_and_retries() {
        let data = patterns(200);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        let data2 = data.clone();
        let attempts = Arc::new(AtomicU64::new(0));
        let attempts_bg = attempts.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (range, end) = read_head(&mut r);
                let n = attempts_bg.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    // Stall after headers until the client times out.
                    let head = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-199/200\r\nContent-Length: 200\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(head.as_bytes());
                    std::thread::sleep(Duration::from_millis(600));
                } else {
                    let from = range.unwrap_or(0);
                    let to = end.min(data2.len() - 1);
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data2.len(),
                        to - from + 1
                    );
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(&data2[from..=to]);
                }
            }
        });
        let mut s = HttpStream::open_config(url, vec![], Arc::default(), None, fast()).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        assert_eq!(all, data);
        assert!(attempts.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn calls_first_byte_hook_only_after_body_bytes() {
        let data = patterns(200);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", l.local_addr().unwrap());
        let data2 = data.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let _ = read_head(&mut r);
                let head = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-199/200\r\nContent-Length: 200\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(head.as_bytes());
                // Send headers first, then wait before the first body byte.
                std::thread::sleep(Duration::from_millis(200));
                let _ = s.write_all(&data2);
            }
        });
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = seen.clone();
        let hook: FirstByteHook = Box::new(move || {
            seen_bg.lock().unwrap().push(Instant::now());
        });
        let mut s = HttpStream::open_with_hook(url, vec![], Arc::default(), Some(hook)).unwrap();
        // open() returned after the headers; no body byte has arrived yet.
        std::thread::sleep(Duration::from_millis(40));
        assert!(seen.lock().unwrap().is_empty());
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        assert_eq!(all, data);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn open_command_streams_and_cleans_up() {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args([
            "/C",
            "for /L %i in (1,1,4000) do @echo 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ]);
        let hooked = Arc::new(AtomicBool::new(false));
        let hooked_bg = hooked.clone();
        let hook: FirstByteHook = Box::new(move || {
            hooked_bg.store(true, Ordering::Relaxed);
        });
        let mut s = HttpStream::open_command(cmd, 0, Arc::default(), Some(hook)).unwrap();
        let part_path = s.path.clone();
        assert!(part_path.exists());
        assert!(hooked.load(Ordering::Relaxed));
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).unwrap();
        assert!(buf.len() > 256 * 1024);
        drop(s);
        assert!(!part_path.exists());
    }

    #[test]
    fn live_archive_encoded_resolve_streams() {
        if std::env::var("DUCKTUNE_LIVE_TESTS").is_err() {
            return;
        }
        let (url, _) = crate::archive::resolve_stream(
            "ngay-mot-nguoi-di-xa-gi-gi-huong-giang-koo-nhac-ballad-viet-buon-tam-trang-nhat-_202108",
        )
        .expect("resolve");
        eprintln!("RESOLVED={url}");
        assert!(!url.contains('+'), "form-encoded plus leaked into path: {url}");
        let s = HttpStream::open(url, vec![], Arc::default()).expect("stream resolved url");
        eprintln!("ENCODED STREAM OK len={}", s.len);
        assert!(s.len > 0);
    }

    #[test]
    fn archive_path_encoding_keeps_spaces_percent20() {
        let v = serde_json::json!({ "files": [{
            "name": "My Song (Live) + More.mp3",
            "format": "VBR MP3",
            "length": "10.5"
        }]});
        let (url, dur) = crate::archive::pick_audio_file(&v, "item-1").unwrap();
        assert!(url.contains("My%20Song"), "{url}");
        assert!(!url.contains("My+Song"), "form plus leaked into path: {url}");
        assert_eq!(dur, 10_500);
    }

    #[test]
    fn live_archive_long_unicode_name_streams() {
        if std::env::var("DUCKTUNE_LIVE_TESTS").is_err() {
            return;
        }
        let url = "https://archive.org/download/ngay-mot-nguoi-di-xa-gi-gi-huong-giang-koo-nhac-ballad-viet-buon-tam-trang-nhat-_202108/Ng%C3%A0y%20M%E1%BB%99t%20Ng%C6%B0%E1%BB%9Di%20%C4%90i%20Xa%20-%20GiGi%20H%C6%B0%C6%A1ng%20Giang%2C%20Koo%20-%20Nh%E1%BA%A1c%20Ballad%20Vi%E1%BB%87t%20Bu%E1%BB%93n%20T%C3%A2m%20Tr%E1%BA%A1ng%20Nh%E1%BA%A5t%202021%20(Vol.%2010)%20-%20V.A%20-%20Playlist%20NhacCuaTui.mp3";
        match HttpStream::open(url.to_string(), vec![], Arc::default()) {
            Ok(s) => {
                eprintln!("LIVE OK len={} ct={}", s.len, s.content_type);
                assert!(s.len > 0);
            }
            Err(e) => panic!("LIVE stream failed: {e:#}"),
        }
    }

    #[test]
    fn live_archive_probe_reports_playable() {
        if std::env::var("DUCKTUNE_LIVE_TESTS").is_err() {
            return;
        }
        let ok = crate::archive::item_has_playable_audio(
            "ngay-mot-nguoi-di-xa-gi-gi-huong-giang-koo-nhac-ballad-viet-buon-tam-trang-nhat-_202108",
        );
        eprintln!("LIVE probe = {ok:?}");
        assert_eq!(ok.unwrap_or(false), true);
    }
}

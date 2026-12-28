//! Optional diagnostics helpers (Windows). Only call when enabled.
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessTimes,
};
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;

pub struct DiagInfo {
    pub ram_mb: f64,
    pub cpu_percent: f64,
    pub threads: u32,
    pub ytdlp_running: bool,
    pub deno_running: bool,
}

static PREV_PROC_100NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PREV_WALL_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Own thread count plus whether `yt-dlp.exe` / `deno.exe` run, from one
/// `NtQuerySystemInformation` call. Walking the Toolhelp thread list costs
/// tens of milliseconds on machines with many threads, so it is avoided.
fn system_processes() -> (u32, bool, bool) {
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    let mut threads = 0u32;
    let mut ytdlp_running = false;
    let mut deno_running = false;
    let pid = unsafe { GetCurrentProcessId() } as usize;
    let mut cap_bytes: usize = 256 * 1024;
    let mut buf: Vec<u64> = Vec::new();
    for _ in 0..4 {
        let words = cap_bytes.div_ceil(8);
        buf.clear();
        buf.resize(words, 0);
        let mut needed = 0u32;
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                buf.as_mut_ptr().cast(),
                (words * 8) as u32,
                &mut needed,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH || needed as usize > words * 8 {
            cap_bytes = (needed as usize).max(cap_bytes * 2) + 64 * 1024;
            continue;
        }
        if status < 0 {
            break;
        }
        let total = words * 8;
        let base = buf.as_ptr() as *const u8;
        let mut off = 0usize;
        while off + std::mem::size_of::<SYSTEM_PROCESS_INFORMATION>() <= total {
            let info = unsafe { &*(base.add(off) as *const SYSTEM_PROCESS_INFORMATION) };
            if info.UniqueProcessId as usize == pid {
                threads = info.NumberOfThreads;
            }
            let name = &info.ImageName;
            if !name.Buffer.is_null() && name.Length > 0 {
                let len = name.Length as usize;
                let addr = name.Buffer as usize;
                // The name points inside the returned buffer; skip anything else.
                if addr >= base as usize && addr + len <= base as usize + total {
                    let units = len / 2;
                    let chars = unsafe { std::slice::from_raw_parts(name.Buffer, units) };
                    let s: String = char::decode_utf16(chars.iter().copied())
                        .map(|c| c.unwrap_or('\u{FFFD}'))
                        .collect();
                    if s.eq_ignore_ascii_case("yt-dlp.exe") {
                        ytdlp_running = true;
                    } else if s.eq_ignore_ascii_case("deno.exe") {
                        deno_running = true;
                    }
                }
            }
            let next = info.NextEntryOffset as usize;
            if next == 0 {
                break;
            }
            off = off.saturating_add(next);
        }
        break;
    }
    (threads, ytdlp_running, deno_running)
}

fn process_resources() -> (f64, f64) {
    unsafe {
        let proc = GetCurrentProcess();
        let mut ram_mb = 0.0;
        let mut pmc_ex: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        pmc_ex.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if GetProcessMemoryInfo(
            proc,
            (&mut pmc_ex as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            pmc_ex.cb,
        ) != 0
        {
            let bytes = if pmc_ex.PrivateUsage > 0 {
                pmc_ex.PrivateUsage
            } else {
                pmc_ex.WorkingSetSize
            };
            ram_mb = bytes as f64 / (1024.0 * 1024.0);
        }

        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let cpu_now =
            if GetProcessTimes(proc, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                filetime_to_u64(kernel) + filetime_to_u64(user)
            } else {
                0
            };

        let wall_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let prev_proc = PREV_PROC_100NS.swap(cpu_now, std::sync::atomic::Ordering::Relaxed);
        let prev_wall = PREV_WALL_NS.swap(wall_now, std::sync::atomic::Ordering::Relaxed);
        let cpu_percent = if prev_wall != 0 && wall_now > prev_wall {
            let dproc = cpu_now.saturating_sub(prev_proc) as f64;
            let wall_100ns = (wall_now - prev_wall) / 100;
            let cores = std::thread::available_parallelism()
                .map(|n| n.get() as f64)
                .unwrap_or(1.0);
            if wall_100ns > 0 {
                (dproc / (wall_100ns as f64 * cores) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        } else {
            0.0
        };
        (ram_mb, cpu_percent)
    }
}

pub fn collect() -> DiagInfo {
    let (ram_mb, cpu_percent) = process_resources();
    let (threads, ytdlp_running, deno_running) = system_processes();

    DiagInfo {
        ram_mb,
        cpu_percent,
        threads,
        ytdlp_running,
        deno_running,
    }
}

const MAX_LOGS: usize = 120;

fn log_buf() -> &'static Mutex<VecDeque<String>> {
    static BUF: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
    BUF.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_LOGS)))
}

/// Append a timestamped debug log entry to the in-memory ring buffer.
pub fn log(cat: &str, msg: impl AsRef<str>) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = (now.as_secs() + 7 * 3600) % 86400;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let ms = now.subsec_millis();
    let line = format!("[{h:02}:{m:02}:{s:02}.{ms:03}] [{cat}] {}", msg.as_ref());
    if let Ok(mut g) = log_buf().lock() {
        if g.len() >= MAX_LOGS {
            g.pop_front();
        }
        g.push_back(line);
    }
}

/// Return a snapshot of recent debug logs (oldest first).
pub fn recent_logs() -> Vec<String> {
    log_buf()
        .lock()
        .map(|g| g.iter().cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_reports_own_process() {
        let info = collect();
        assert!(info.threads >= 1, "threads={}", info.threads);
        assert!(info.ram_mb > 0.0, "ram_mb={}", info.ram_mb);
        assert!(info.cpu_percent >= 0.0);
    }
}

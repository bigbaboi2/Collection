//! Windows system tray icon & startup registry integration.
use crate::engine::Cmd;
use crate::ui::icons::app_icon_data;
use eframe::egui;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{Receiver, Sender, channel};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HICON, HWND_MESSAGE,
    IDI_APPLICATION, LoadIconW, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TrackPopupMenu,
    TranslateMessage, WM_APP, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WNDCLASSEXW,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APP_VALUE: &str = "DuckTune";

const WM_TRAY_ICON: u32 = WM_APP + 1;
const WM_TRAY_QUIT: u32 = WM_APP + 2;

const CMD_SHOW: u32 = 1001;
const CMD_TOGGLE: u32 = 1002;
const CMD_NEXT: u32 = 1003;
const CMD_QUIT: u32 = 1004;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCmd {
    Show,
    TogglePlay,
    Next,
    Quit,
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn startup_command(exe: &std::path::Path, start_minimized: bool) -> String {
    let p = exe.display();
    if start_minimized {
        format!("\"{p}\" --minimized")
    } else {
        format!("\"{p}\"")
    }
}

/// Add or remove `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DuckTune`.
pub fn sync_startup(enable: bool, start_minimized: bool) -> Result<(), String> {
    let subkey = wide(RUN_KEY);
    let val_name = wide(APP_VALUE);
    unsafe {
        let mut hkey: HKEY = null_mut();
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if rc != 0 {
            return Err(format!("Không mở được Registry Run (mã lỗi {rc})"));
        }
        let res = if enable {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = wide(&startup_command(&exe, start_minimized));
            let bytes = (cmd.len() * 2) as u32;
            let rc2 = RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                cmd.as_ptr() as *const u8,
                bytes,
            );
            if rc2 == 0 {
                Ok(())
            } else {
                Err(format!("Không ghi được Registry Run (mã lỗi {rc2})"))
            }
        } else {
            let rc2 = RegDeleteValueW(hkey, val_name.as_ptr());
            // ERROR_FILE_NOT_FOUND (2) means already absent.
            if rc2 == 0 || rc2 == 2 {
                Ok(())
            } else {
                Err(format!("Không xóa được Registry Run (mã lỗi {rc2})"))
            }
        };
        RegCloseKey(hkey);
        res
    }
}

fn build_tray_icon() -> HICON {
    let icon = app_icon_data();
    let target = 32usize;
    let src_w = icon.width as usize;
    let src_h = icon.height as usize;
    if src_w > 0 && src_h > 0 && icon.rgba.len() == src_w * src_h * 4 {
        let mut bgra = vec![0u8; target * target * 4];
        let mask = vec![0u8; (target * target) / 8];
        for y in 0..target {
            let sy = y * src_h / target;
            for x in 0..target {
                let sx = x * src_w / target;
                let si = (sy * src_w + sx) * 4;
                let di = (y * target + x) * 4;
                bgra[di] = icon.rgba[si + 2];
                bgra[di + 1] = icon.rgba[si + 1];
                bgra[di + 2] = icon.rgba[si];
                bgra[di + 3] = icon.rgba[si + 3];
            }
        }
        let h = unsafe {
            CreateIcon(
                null_mut(),
                target as i32,
                target as i32,
                1,
                32,
                mask.as_ptr(),
                bgra.as_ptr(),
            )
        };
        if !h.is_null() {
            return h;
        }
    }
    unsafe { LoadIconW(null_mut(), IDI_APPLICATION) }
}

struct TrayContext {
    tx: Sender<TrayCmd>,
    engine_tx: Sender<Cmd>,
    main_hwnd: isize,
    egui_ctx: egui::Context,
}

static TRAY_CTX: std::sync::Mutex<Option<TrayContext>> = std::sync::Mutex::new(None);

fn emit(cmd: TrayCmd) {
    if let Ok(g) = TRAY_CTX.lock() {
        if let Some(c) = g.as_ref() {
            match cmd {
                TrayCmd::TogglePlay => {
                    let _ = c.engine_tx.send(Cmd::Toggle);
                    return;
                }
                TrayCmd::Next => {
                    let _ = c.engine_tx.send(Cmd::Next);
                    return;
                }
                TrayCmd::Show | TrayCmd::Quit => {}
            }
            let _ = c.tx.send(cmd);
            c.egui_ctx.request_repaint();
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_ICON => {
            let ev = (lparam as u32) & 0xFFFF;
            match ev {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => emit(TrayCmd::Show),
                WM_RBUTTONUP => unsafe {
                    let menu = CreatePopupMenu();
                    if !menu.is_null() {
                        let s_show = wide("Mở DuckTune");
                        let s_toggle = wide("Phát / Tạm dừng");
                        let s_next = wide("Bài tiếp theo");
                        let s_quit = wide("Thoát DuckTune");
                        AppendMenuW(menu, MF_STRING, CMD_SHOW as usize, s_show.as_ptr());
                        AppendMenuW(menu, MF_SEPARATOR, 0, null());
                        AppendMenuW(menu, MF_STRING, CMD_TOGGLE as usize, s_toggle.as_ptr());
                        AppendMenuW(menu, MF_STRING, CMD_NEXT as usize, s_next.as_ptr());
                        AppendMenuW(menu, MF_SEPARATOR, 0, null());
                        AppendMenuW(menu, MF_STRING, CMD_QUIT as usize, s_quit.as_ptr());
                        let mut pt = POINT { x: 0, y: 0 };
                        GetCursorPos(&mut pt);
                        SetForegroundWindow(hwnd);
                        let cmd = TrackPopupMenu(
                            menu,
                            TPM_RETURNCMD | TPM_NONOTIFY,
                            pt.x,
                            pt.y,
                            0,
                            hwnd,
                            null(),
                        ) as u32;
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                        DestroyMenu(menu);
                        match cmd {
                            CMD_SHOW => emit(TrayCmd::Show),
                            CMD_TOGGLE => emit(TrayCmd::TogglePlay),
                            CMD_NEXT => emit(TrayCmd::Next),
                            CMD_QUIT => emit(TrayCmd::Quit),
                            _ => {}
                        }
                    }
                },
                _ => {}
            }
            0
        }
        WM_TRAY_QUIT => unsafe {
            DestroyWindow(hwnd);
            0
        },
        WM_DESTROY => unsafe {
            PostQuitMessage(0);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub struct TrayHandle {
    rx: Receiver<TrayCmd>,
    hwnd: std::sync::Arc<std::sync::atomic::AtomicIsize>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TrayHandle {
    pub fn start(egui_ctx: egui::Context, engine_tx: Sender<Cmd>, main_hwnd: isize) -> Self {
        let (tx, rx) = channel();
        if let Ok(mut g) = TRAY_CTX.lock() {
            *g = Some(TrayContext {
                tx,
                engine_tx,
                main_hwnd,
                egui_ctx,
            });
        }
        let hwnd_atom = std::sync::Arc::new(std::sync::atomic::AtomicIsize::new(0));
        let hwnd_bg = hwnd_atom.clone();
        let (htx, hrx) = channel();
        let thread = std::thread::spawn(move || unsafe {
            let hinst = GetModuleHandleW(null());
            let cls = wide("DuckTuneTrayWnd");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: null_mut(),
                hCursor: null_mut(),
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: cls.as_ptr(),
                hIconSm: null_mut(),
            };
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                0,
                cls.as_ptr(),
                cls.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                hinst,
                null(),
            );
            hwnd_bg.store(hwnd as isize, std::sync::atomic::Ordering::Release);
            let _ = htx.send(hwnd as isize);
            if hwnd.is_null() {
                return;
            }
            let hicon = build_tray_icon();
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY_ICON;
            nid.hIcon = hicon;
            let tip = wide("DuckTune — Nhạc đa nguồn");
            let n = tip.len().min(nid.szTip.len());
            nid.szTip[..n].copy_from_slice(&tip[..n]);
            Shell_NotifyIconW(NIM_ADD, &mut nid);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            Shell_NotifyIconW(NIM_DELETE, &mut nid);
            if !hicon.is_null() {
                DestroyIcon(hicon);
            }
        });
        let _ = hrx.recv_timeout(std::time::Duration::from_millis(500));
        Self {
            rx,
            hwnd: hwnd_atom,
            thread: Some(thread),
        }
    }

    pub fn try_recv(&self) -> Option<TrayCmd> {
        self.rx.try_recv().ok()
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        let h = self.hwnd.load(std::sync::atomic::Ordering::Acquire);
        if h != 0 {
            unsafe {
                PostMessageW(h as HWND, WM_TRAY_QUIT, 0, 0);
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Ok(mut g) = TRAY_CTX.lock() {
            *g = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn startup_command_formats_minimized_flag() {
        let exe = Path::new(r"C:\Apps\DuckTune.exe");
        assert_eq!(startup_command(exe, false), r#""C:\Apps\DuckTune.exe""#);
        assert_eq!(
            startup_command(exe, true),
            r#""C:\Apps\DuckTune.exe" --minimized"#
        );
    }
}

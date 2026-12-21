//! Envoltórios finos sobre o Win32: clipboard, SendInput, janela em primeiro plano, log.
#![allow(clippy::missing_safety_doc)]

use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{GlobalFree, HWND};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};

const CF_UNICODETEXT: u32 = 13;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------- clipboard ----------

/// Estado do clipboard antes da cópia, para restaurar depois.
pub enum Snapshot {
    Text(String),
    Empty,
    /// Formatos não textuais: não conseguimos restaurar, então deixamos como está.
    Other,
}

pub fn seq() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

fn open() -> bool {
    for _ in 0..20 {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    false
}

fn read_unicode_open() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            return None;
        }
        let p = GlobalLock(h) as *const u16;
        if p.is_null() {
            return None;
        }
        let max = GlobalSize(h) / 2;
        let mut n = 0;
        while n < max && *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        GlobalUnlock(h);
        Some(s)
    }
}

pub fn get_text() -> Option<String> {
    if !open() {
        return None;
    }
    let s = read_unicode_open();
    unsafe { CloseClipboard() };
    s
}

pub fn snapshot() -> Snapshot {
    if !open() {
        return Snapshot::Other;
    }
    let r = unsafe {
        if CountClipboardFormats() == 0 {
            Snapshot::Empty
        } else {
            match read_unicode_open() {
                Some(t) => Snapshot::Text(t),
                None => Snapshot::Other,
            }
        }
    };
    unsafe { CloseClipboard() };
    r
}

pub fn restore(s: Snapshot) {
    match s {
        Snapshot::Other => {}
        Snapshot::Empty => {
            if open() {
                unsafe {
                    EmptyClipboard();
                    CloseClipboard();
                }
            }
        }
        Snapshot::Text(t) => {
            let w = wide(&t);
            if !open() {
                return;
            }
            unsafe {
                EmptyClipboard();
                let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
                if !h.is_null() {
                    let p = GlobalLock(h) as *mut u16;
                    if p.is_null() {
                        GlobalFree(h);
                    } else {
                        std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                        GlobalUnlock(h);
                        if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                            GlobalFree(h);
                        }
                    }
                }
                CloseClipboard();
            }
        }
    }
}

// ---------- teclado ----------

fn key_input(vk: u16, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 },
        },
    }
}

pub fn is_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

/// Aperta `keys` em ordem e solta em ordem inversa (num único SendInput).
/// Modificadores já pressionados fisicamente não são repetidos.
pub fn chord(keys: &[u16]) {
    let mut ins: Vec<INPUT> = Vec::with_capacity(keys.len() * 2);
    let held: Vec<bool> = keys.iter().map(|&k| matches!(k, VK_CONTROL | VK_SHIFT | VK_MENU) && is_down(k)).collect();
    for (i, &k) in keys.iter().enumerate() {
        if !held[i] {
            ins.push(key_input(k, false));
        }
    }
    for (i, &k) in keys.iter().enumerate().rev() {
        if !held[i] {
            ins.push(key_input(k, true));
        }
    }
    unsafe { SendInput(ins.len() as u32, ins.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
}

pub const VK_C: u16 = 0x43;
pub const VK_Q: u16 = 0x51;
pub const VK_ESC: u16 = VK_ESCAPE;
pub const CTRL: u16 = VK_CONTROL;
pub const ALT: u16 = VK_MENU;

/// Ctrl+Alt+C (cópia avançada do jogo) num único SendInput. Ctrl/Alt já pressionados fisicamente
/// não são repetidos; Shift pressionado é solto antes e pressionado de novo depois, para o jogo
/// não ver Ctrl+Alt+Shift+C (atalho com clique do meio + Shift).
pub fn copy_advanced() {
    let mut ins: Vec<INPUT> = Vec::with_capacity(9);
    let shift = is_down(VK_SHIFT);
    if shift {
        ins.push(key_input(VK_SHIFT, true));
    }
    let keys = [CTRL, ALT, VK_C];
    let held: Vec<bool> = keys.iter().map(|&k| matches!(k, VK_CONTROL | VK_MENU) && is_down(k)).collect();
    for (i, &k) in keys.iter().enumerate() {
        if !held[i] {
            ins.push(key_input(k, false));
        }
    }
    for (i, &k) in keys.iter().enumerate().rev() {
        if !held[i] {
            ins.push(key_input(k, true));
        }
    }
    if shift {
        ins.push(key_input(VK_SHIFT, false));
    }
    unsafe { SendInput(ins.len() as u32, ins.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
}

// ---------- janela ----------

/// A janela em primeiro plano é o jogo?
pub fn game_is_foreground(title_prefix: &str) -> bool {
    foreground_title().starts_with(title_prefix)
}

pub fn foreground_title() -> String {
    unsafe {
        let h: HWND = GetForegroundWindow();
        if h.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 128];
        let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

// ---------- log ----------

pub fn log_path() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_default();
    base.join("ExileCodex").join("overlay.log")
}

/// Anexa uma linha ao log; recomeça o arquivo se passar de 128 KB.
pub fn log(msg: &str) {
    use std::io::Write;
    let p = log_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let big = std::fs::metadata(&p).map(|m| m.len() > 128 * 1024).unwrap_or(false);
    let mut o = std::fs::OpenOptions::new();
    o.create(true);
    if big {
        o.write(true).truncate(true);
    } else {
        o.append(true);
    }
    if let Ok(mut f) = o.open(&p) {
        let t = exc_core::economy::now_secs();
        let _ = writeln!(f, "[{}:{:02}:{:02}Z] {msg}", t / 3600 % 24, t / 60 % 60, t % 60);
    }
}

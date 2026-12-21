//! Gancho de mouse de baixo nível (WH_MOUSE_LL) só para o clique do meio com modificador.
//!
//! O callback é mínimo: confere o modificador, confere se o jogo está em primeiro plano, avisa a
//! janela por mensagem e engole o clique (descida e subida), para o jogo não ver o clique do
//! meio. Qualquer outro evento passa direto. Nenhum trabalho de verdade roda aqui.

use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_MENU, VK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::config::{M_ALT, M_CTRL, M_SHIFT, Mouse};
use crate::sys;

pub const ACT_PRICE: usize = 1;
pub const ACT_HISTORY: usize = 2;

static TARGET: AtomicIsize = AtomicIsize::new(0);
static MSG: AtomicU32 = AtomicU32::new(0);
/// Modificadores exigidos por ação (0 = desligada).
static PRICE_MODS: AtomicU32 = AtomicU32::new(0);
static HISTORY_MODS: AtomicU32 = AtomicU32::new(0);
static HOOK: AtomicIsize = AtomicIsize::new(0);
/// A descida foi engolida: a subida correspondente também.
static SWALLOW_UP: AtomicBool = AtomicBool::new(false);
/// Prefixo do título da janela do jogo.
static GAME: OnceLock<&'static str> = OnceLock::new();

fn mods_down() -> u32 {
    let mut m = 0;
    if sys::is_down(VK_MENU) {
        m |= M_ALT;
    }
    if sys::is_down(VK_SHIFT) {
        m |= M_SHIFT;
    }
    if sys::is_down(VK_CONTROL) {
        m |= M_CTRL;
    }
    m
}

/// Qual ação (se alguma) casa com os modificadores atuais (correspondência exata).
pub fn action_for(down: u32, price: u32, history: u32) -> usize {
    if down == 0 {
        0
    } else if down == price {
        ACT_PRICE
    } else if down == history {
        ACT_HISTORY
    } else {
        0
    }
}

unsafe extern "system" fn proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0 {
        // Eventos injetados (flag LLMHF_INJECTED) nunca são do usuário.
        let injected = unsafe { (*(lp as *const MSLLHOOKSTRUCT)).flags } & 1 != 0;
        if !injected {
            match wp as u32 {
                WM_MBUTTONDOWN => {
                    let act = action_for(mods_down(), PRICE_MODS.load(Ordering::Relaxed), HISTORY_MODS.load(Ordering::Relaxed));
                    let game = GAME.get().copied().unwrap_or("Path of Exile 2");
                    if act != 0 && sys::game_is_foreground(game) {
                        SWALLOW_UP.store(true, Ordering::SeqCst);
                        unsafe { PostMessageW(TARGET.load(Ordering::Relaxed) as HWND, MSG.load(Ordering::Relaxed), act, 0) };
                        return 1;
                    }
                    SWALLOW_UP.store(false, Ordering::SeqCst);
                }
                WM_MBUTTONUP => {
                    if SWALLOW_UP.swap(false, Ordering::SeqCst) {
                        return 1;
                    }
                }
                _ => {}
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wp, lp) }
}

/// Instala o gancho se alguma ação de mouse estiver configurada. Devolve se está ativo.
pub fn install(hwnd: HWND, msg: u32, game: &'static str, price: Option<Mouse>, history: Option<Mouse>) -> bool {
    if price.is_none() && history.is_none() {
        return false;
    }
    let _ = GAME.set(game);
    TARGET.store(hwnd as isize, Ordering::Relaxed);
    MSG.store(msg, Ordering::Relaxed);
    PRICE_MODS.store(price.map_or(0, |m| m.mods), Ordering::Relaxed);
    HISTORY_MODS.store(history.map_or(0, |m| m.mods), Ordering::Relaxed);
    let h = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(proc), GetModuleHandleW(std::ptr::null()), 0) };
    HOOK.store(h as isize, Ordering::Relaxed);
    !h.is_null()
}

pub fn uninstall() {
    let h = HOOK.swap(0, Ordering::Relaxed);
    if h != 0 {
        unsafe { UnhookWindowsHookEx(h as _) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_is_exact() {
        assert_eq!(action_for(M_ALT, M_ALT, M_SHIFT), ACT_PRICE);
        assert_eq!(action_for(M_SHIFT, M_ALT, M_SHIFT), ACT_HISTORY);
        assert_eq!(action_for(M_ALT | M_SHIFT, M_ALT, M_SHIFT), 0);
        assert_eq!(action_for(0, 0, 0), 0);
        assert_eq!(action_for(M_CTRL, M_ALT, 0), 0);
    }
}

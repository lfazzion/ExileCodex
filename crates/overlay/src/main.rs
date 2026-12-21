//! exc-overlay: preço de item por atalho global, lendo só o texto copiado pelo jogo (Ctrl+Alt+C).
//! Nunca toca na memória do jogo. Uma tecla = uma ação.
//!
//! Win32 puro via `windows-sys`: sem runtime, sem janela de console, sem fila de eventos além do
//! `GetMessage` (CPU ociosa = 0; o único timer só existe enquanto o popup está visível).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod data;
mod rare;
mod sys;
mod view;

use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use view::{Line, Style};

// ---------- configuração (constantes) ----------
/// Só age quando a janela em primeiro plano começa com este título.
const GAME_TITLE: &str = "Path of Exile 2";
/// Atalho de preço: Ctrl+D.
const PRICE_MODS: u32 = MOD_CONTROL | MOD_NOREPEAT;
const PRICE_VK: u32 = sys::VK_D as u32;
/// Sair: Ctrl+Shift+Q.
const QUIT_MODS: u32 = MOD_CONTROL | MOD_SHIFT;
const QUIT_VK: u32 = sys::VK_Q as u32;
/// Espera máxima pela cópia do jogo em cada tentativa.
const COPY_WAIT: Duration = Duration::from_millis(150);
const POPUP_LIFETIME: Duration = Duration::from_secs(6);
/// Fecha se o mouse andar mais que isto (px a 96 dpi) de onde o popup abriu.
const MOVE_CLOSE_PX: i32 = 150;
const ALPHA: u8 = 235;
const FONT_PT: i32 = 11;
const MAX_TEXT_W: i32 = 520; // px a 96 dpi

const ID_PRICE: i32 = 1;
const ID_QUIT: i32 = 2;
const TIMER_POLL: usize = 1;
const TIMER_REHOOK: usize = 2;
const WM_RARE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
/// Enviada por uma segunda instância: mostra o aviso de novo.
const WM_BALLOON: u32 = WM_APP + 3;
const TRAY_ID: u32 = 1;
const CMD_REFRESH: usize = 101;
const CMD_LOG: usize = 102;
const CMD_QUIT: usize = 103;
const TIP: &str = "ExileCodex \u{2014} Ctrl+D sobre um item";
const BALLOON_TITLE: &str = "ExileCodex ativo";
const BALLOON_TEXT: &str = "Passe o mouse sobre um item no jogo e aperte Ctrl+D. Ctrl+Shift+Q fecha.";

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);

static GEN: AtomicU64 = AtomicU64::new(0);

struct Ui {
    lines: RefCell<Vec<Line>>,
    /// Linhas fixas (sem o marcador "consultando"), base para a resposta do trade.
    header: RefCell<Vec<Line>>,
    visible: Cell<bool>,
    origin: Cell<POINT>,
    pos: Cell<POINT>,
    opened: Cell<Option<Instant>>,
    dpi: Cell<u32>,
    /// (dpi, fonte normal, fonte negrito)
    fonts: Cell<(u32, isize, isize)>,
}

thread_local! {
    static UI: Ui = const { Ui {
        lines: RefCell::new(Vec::new()),
        header: RefCell::new(Vec::new()),
        visible: Cell::new(false),
        origin: Cell::new(POINT { x: 0, y: 0 }),
        pos: Cell::new(POINT { x: 0, y: 0 }),
        opened: Cell::new(None),
        dpi: Cell::new(96),
        fonts: Cell::new((0, 0, 0)),
    } };
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

fn style_color(s: Style) -> u32 {
    match s {
        Style::Title => rgb(255, 214, 120),
        Style::Sub => rgb(170, 175, 190),
        Style::Value => rgb(120, 230, 150),
        Style::Dim => rgb(130, 135, 145),
        Style::Warn => rgb(255, 170, 90),
    }
}

fn is_bold(s: Style) -> bool {
    matches!(s, Style::Title | Style::Value)
}

fn ensure_fonts(ui: &Ui, dpi: u32) -> (isize, isize) {
    let (d, n, b) = ui.fonts.get();
    if d == dpi && n != 0 {
        return (n, b);
    }
    unsafe {
        if n != 0 {
            DeleteObject(n as _);
            DeleteObject(b as _);
        }
        let face = sys::wide("Segoe UI");
        let h = -(FONT_PT * dpi as i32 / 72);
        let mk = |w: i32| CreateFontW(h, 0, 0, 0, w, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()) as isize;
        let (n, b) = (mk(400), mk(700));
        ui.fonts.set((dpi, n, b));
        (n, b)
    }
}

fn monitor_dpi(p: POINT) -> (HMONITOR, u32) {
    unsafe {
        let m = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        let (mut x, mut y) = (96u32, 96u32);
        if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y) != 0 || x == 0 {
            x = 96;
        }
        (m, x)
    }
}

/// Mede, posiciona e mostra o popup sem ativá-lo. `keep_pos`: atualização do mesmo popup (trade).
fn show(hwnd: HWND, lines: Vec<Line>, keep_pos: bool) {
    UI.with(|ui| unsafe {
        let mut cp = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cp);
        if !keep_pos {
            ui.origin.set(cp);
        }
        let (mon, dpi) = monitor_dpi(ui.origin.get());
        ui.dpi.set(dpi);
        let s = |v: i32| v * dpi as i32 / 96;
        let (fnt, bold) = ensure_fonts(ui, dpi);

        // Mede.
        let dc = GetDC(hwnd);
        let (mut w, mut h) = (0, 0);
        for l in &lines {
            SelectObject(dc, if is_bold(l.style) { bold } else { fnt } as _);
            let t: Vec<u16> = l.text.encode_utf16().collect();
            let mut sz = SIZE { cx: 0, cy: 0 };
            GetTextExtentPoint32W(dc, t.as_ptr(), t.len() as i32, &mut sz);
            w = w.max(sz.cx.min(s(MAX_TEXT_W)));
            h += sz.cy + s(2);
        }
        ReleaseDC(hwnd, dc);
        let pad = s(10);
        let (w, h) = (w + 2 * pad, h + 2 * pad);

        // Posiciona perto do cursor, dentro da área útil do monitor.
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let (mut x, mut y) = if keep_pos { (ui.pos.get().x, ui.pos.get().y) } else { (cp.x + s(20), cp.y + s(20)) };
        if x + w > wa.right {
            x = if keep_pos { wa.right - w } else { cp.x - s(20) - w };
        }
        if y + h > wa.bottom {
            y = wa.bottom - h;
        }
        x = x.max(wa.left);
        y = y.max(wa.top);
        ui.pos.set(POINT { x, y });

        *ui.lines.borrow_mut() = lines;
        ui.visible.set(true);
        ui.opened.set(Some(Instant::now()));
        let ok = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        sys::log(&format!("popup em ({x},{y}) {w}x{h}, ok={ok}"));
        InvalidateRect(hwnd, null(), 0);
        SetTimer(hwnd, TIMER_POLL, 50, None);
    });
}

fn hide(hwnd: HWND) {
    UI.with(|ui| {
        ui.visible.set(false);
        ui.opened.set(None);
    });
    unsafe {
        KillTimer(hwnd, TIMER_POLL);
        ShowWindow(hwnd, SW_HIDE);
    }
}

fn paint(hwnd: HWND) {
    UI.with(|ui| unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        // Buffer em memória: sem cintilação quando o resultado do trade chega.
        let mdc = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mdc, bmp as _);

        let bg = CreateSolidBrush(rgb(22, 22, 28));
        FillRect(mdc, &rc, bg);
        DeleteObject(bg as _);
        let bd = CreateSolidBrush(rgb(70, 70, 84));
        FrameRect(mdc, &rc, bd);
        DeleteObject(bd as _);

        let dpi = ui.dpi.get();
        let s = |v: i32| v * dpi as i32 / 96;
        let (_, fnt, bold) = ui.fonts.get();
        SetBkMode(mdc, TRANSPARENT as i32);
        let mut y = s(10);
        for l in ui.lines.borrow().iter() {
            SelectObject(mdc, if is_bold(l.style) { bold } else { fnt } as _);
            SetTextColor(mdc, style_color(l.style));
            let t: Vec<u16> = l.text.encode_utf16().collect();
            TextOutW(mdc, s(10), y, t.as_ptr(), t.len() as i32);
            let mut sz = SIZE { cx: 0, cy: 0 };
            GetTextExtentPoint32W(mdc, t.as_ptr(), t.len() as i32, &mut sz);
            y += sz.cy + s(2);
        }
        BitBlt(hdc, 0, 0, w, h, mdc, 0, 0, SRCCOPY);
        SelectObject(mdc, old);
        DeleteObject(bmp as _);
        DeleteDC(mdc);
        EndPaint(hwnd, &ps);
    });
}

/// Poll leve enquanto o popup está aberto: Esc, mouse longe, tempo. Não captura Esc do jogo.
fn poll(hwnd: HWND) {
    let (open, origin, opened, dpi) = UI.with(|u| (u.visible.get(), u.origin.get(), u.opened.get(), u.dpi.get()));
    if !open {
        hide(hwnd);
        return;
    }
    let mut cp = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut cp) };
    let lim = MOVE_CLOSE_PX * dpi as i32 / 96;
    let (dx, dy) = (cp.x - origin.x, cp.y - origin.y);
    let far = dx * dx + dy * dy > lim * lim;
    let old = opened.is_some_and(|t| t.elapsed() > POPUP_LIFETIME);
    if sys::is_down(sys::VK_ESC) || far || old {
        hide(hwnd);
    }
}

/// Copia o item do jogo e devolve o texto + resposta. Restaura o clipboard do usuário.
fn capture(d: &data::Data) -> Option<(String, view::Reply)> {
    let now = exc_core::economy::now_secs();
    // Avançado (com tiers/afixos) primeiro; simples como reserva se o parse falhar.
    for keys in [&[sys::CTRL, sys::ALT, sys::VK_C][..], &[sys::CTRL, sys::VK_C][..]] {
        let before = sys::seq();
        sys::chord(keys);
        let t0 = Instant::now();
        while sys::seq() == before && t0.elapsed() < COPY_WAIT {
            std::thread::sleep(Duration::from_millis(2));
        }
        if sys::seq() == before {
            sys::log(&format!("copiar {keys:x?}: clipboard não mudou em {COPY_WAIT:?}"));
            continue;
        }
        let got = sys::get_text();
        if got.is_none() {
            sys::log("clipboard mudou mas sem texto");
        }
        if let Some(text) = got {
            match view::evaluate(&text, d.cache.as_deref(), d.names.as_deref(), now) {
                Ok(r) => return Some((text, r)),
                Err(e) => sys::log(&format!("item não reconhecido ({keys:x?}): {e:#}")),
            }
        }
    }
    None
}

fn on_price(hwnd: HWND) {
    let title = sys::foreground_title();
    sys::log(&format!("Ctrl+D: janela em foco = {title:?}"));
    if !title.starts_with(GAME_TITLE) {
        // Não é o jogo: devolve a tecla ao app em foco. O atalho fica solto por um instante
        // (o SendInput é assíncrono; religar já faria o próprio Ctrl+D disparar de novo).
        unsafe { UnregisterHotKey(hwnd, ID_PRICE) };
        sys::chord(&[sys::CTRL, sys::VK_D]);
        unsafe { SetTimer(hwnd, TIMER_REHOOK, 80, None) };
        return;
    }
    let d = data::current();
    let prev = sys::snapshot();
    let got = capture(&d);
    sys::restore(prev);

    present(hwnd, got, d);
}

/// Mostra a resposta (ou o aviso de nada copiado) e dispara a consulta de raro, se couber.
fn present(hwnd: HWND, got: Option<(String, view::Reply)>, d: data::Data) {
    let generation = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    match got {
        Some((text, reply)) => {
            let mut lines = reply.lines;
            if reply.wants_trade {
                // Tudo menos o marcador final vira o cabeçalho que o resultado do trade completa.
                let hdr = lines[..lines.len() - 1].to_vec();
                UI.with(|u| *u.header.borrow_mut() = hdr);
                rare::submit(rare::Job { text, data: d, generation, hwnd: hwnd as usize }, deliver);
            }
            show(hwnd, std::mem::take(&mut lines), false);
        }
        None => show(
            hwnd,
            vec![
                Line { text: "Nenhum item copiado".into(), style: Style::Warn },
                Line { text: "aponte o mouse para um item e tente de novo".into(), style: Style::Dim },
            ],
            false,
        ),
    }
}

/// Chamado na thread do trade: devolve o resultado à thread da UI pela fila de mensagens.
fn deliver(hwnd: usize, generation: u64, lines: Vec<Line>) {
    let b = Box::into_raw(Box::new(lines));
    unsafe {
        if PostMessageW(hwnd as HWND, WM_RARE, generation as usize, b as isize) == 0 {
            drop(Box::from_raw(b));
        }
    }
}

fn on_rare_result(hwnd: HWND, generation: u64, lines: Vec<Line>) {
    if generation != GEN.load(Ordering::SeqCst) || !UI.with(|u| u.visible.get()) {
        return;
    }
    let mut all = UI.with(|u| u.header.borrow().clone());
    all.extend(lines);
    show(hwnd, all, true);
}

// ---------- bandeja ----------

fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    for (i, c) in s.encode_utf16().take(N - 1).enumerate() {
        dst[i] = c;
    }
}

/// Ícone 32x32 gerado em memória (losango dourado em disco escuro): sem recurso no exe.
fn make_icon() -> HICON {
    const N: i32 = 32;
    let mut px = vec![0u32; (N * N) as usize];
    let c = (N as f32 - 1.0) / 2.0;
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let r = (dx * dx + dy * dy).sqrt();
            let d = dx.abs() + dy.abs();
            px[(y * N + x) as usize] = if d < 9.0 {
                0xFFFFD678 // dourado
            } else if r < 15.5 {
                0xFF1C1C26 // fundo
            } else {
                0
            };
        }
    }
    unsafe {
        let color = CreateBitmap(N, N, 1, 32, px.as_ptr() as _);
        let mask = CreateBitmap(N, N, 1, 1, null());
        let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&ii);
        DeleteObject(color as _);
        DeleteObject(mask as _);
        icon
    }
}

fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut n: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    n.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    n.hWnd = hwnd;
    n.uID = TRAY_ID;
    n
}

fn tray_add(hwnd: HWND) {
    let mut icon = TRAY_ICON.load(Ordering::Relaxed);
    if icon == 0 {
        icon = make_icon() as isize;
        TRAY_ICON.store(icon, Ordering::Relaxed);
    }
    let mut n = nid(hwnd);
    n.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    n.uCallbackMessage = WM_TRAY;
    n.hIcon = icon as HICON;
    copy_wide(&mut n.szTip, TIP);
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &n) };
    sys::log(&format!("bandeja: ícone adicionado, ok={ok}"));
}

fn balloon(hwnd: HWND, text: &str) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_INFO;
    n.dwInfoFlags = NIIF_INFO;
    copy_wide(&mut n.szInfoTitle, BALLOON_TITLE);
    copy_wide(&mut n.szInfo, text);
    let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &n) };
    sys::log(&format!("bandeja: aviso, ok={ok}"));
}

fn tray_remove(hwnd: HWND) {
    let n = nid(hwnd);
    unsafe { Shell_NotifyIconW(NIM_DELETE, &n) };
    let icon = TRAY_ICON.swap(0, Ordering::Relaxed);
    if icon != 0 {
        unsafe { DestroyIcon(icon as HICON) };
    }
}

fn tray_menu(hwnd: HWND) {
    unsafe {
        let m = CreatePopupMenu();
        AppendMenuW(m, MF_STRING, CMD_REFRESH, sys::wide("Atualizar preços agora").as_ptr());
        AppendMenuW(m, MF_STRING, CMD_LOG, sys::wide("Abrir log").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        AppendMenuW(m, MF_STRING, CMD_QUIT, sys::wide("Sair").as_ptr());
        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p);
        // Sem isto o menu não fecha ao clicar fora.
        SetForegroundWindow(hwnd);
        TrackPopupMenu(m, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, 0, hwnd, null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(m);
    }
}

fn on_command(hwnd: HWND, id: usize) {
    match id {
        CMD_REFRESH => {
            data::refresh_now();
            balloon(hwnd, "Atualizando preços em segundo plano.");
        }
        CMD_LOG => unsafe {
            let p = sys::wide(&sys::log_path().to_string_lossy());
            ShellExecuteW(null_mut(), sys::wide("open").as_ptr(), p.as_ptr(), null(), null(), SW_SHOWNORMAL);
        },
        CMD_QUIT => unsafe {
            DestroyWindow(hwnd);
        },
        _ => {}
    }
}

/// Sufixo opcional (EXC_OVERLAY_INSTANCE) para rodar uma instância de teste ao lado da real.
fn instance_suffix() -> String {
    std::env::var("EXC_OVERLAY_INSTANCE").unwrap_or_default()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            match wp as i32 {
                ID_PRICE => on_price(hwnd),
                ID_QUIT => unsafe {
                    DestroyWindow(hwnd);
                },
                _ => {}
            }
            0
        }
        WM_TIMER => {
            match wp {
                TIMER_POLL => poll(hwnd),
                TIMER_REHOOK => unsafe {
                    KillTimer(hwnd, TIMER_REHOOK);
                    RegisterHotKey(hwnd, ID_PRICE, PRICE_MODS, PRICE_VK);
                },
                _ => {}
            }
            0
        }
        WM_RARE => {
            let lines = *unsafe { Box::from_raw(lp as *mut Vec<Line>) };
            on_rare_result(hwnd, wp as u64, lines);
            0
        }
        WM_TRAY => {
            if matches!((lp & 0xFFFF) as u32, WM_LBUTTONUP | WM_RBUTTONUP) {
                tray_menu(hwnd);
            }
            0
        }
        WM_COMMAND => {
            on_command(hwnd, wp & 0xFFFF);
            0
        }
        WM_BALLOON => {
            balloon(hwnd, BALLOON_TEXT);
            0
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            tray_add(hwnd);
            0
        }
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSEACTIVATE => 3, // MA_NOACTIVATE
        WM_DESTROY => {
            tray_remove(hwnd);
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn main() {
    std::panic::set_hook(Box::new(|i| sys::log(&format!("panic: {i}"))));
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // Instância única.
        let suffix = instance_suffix();
        let name = sys::wide(&format!("Local\\ExileCodexOverlay{suffix}"));
        let class = sys::wide(&format!("ExileCodexOverlay{suffix}"));
        let _mutex = CreateMutexW(null(), 0, name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Já rodando: pede à primeira instância que mostre o aviso de novo.
            let first = FindWindowW(class.as_ptr(), null());
            if !first.is_null() {
                PostMessageW(first, WM_BALLOON, 0, 0);
            }
            return;
        }

        data::load_from_disk();
        data::spawn_refresher();

        let hinst = GetModuleHandleW(null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);

        let title = sys::wide("ExileCodex Overlay");
        // Topmost, fora do Alt+Tab, nunca ativa e transparente ao mouse (clique passa para o jogo).
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            sys::log("CreateWindowExW falhou");
            return;
        }
        SetLayeredWindowAttributes(hwnd, 0, ALPHA, LWA_ALPHA);

        TASKBAR_CREATED.store(RegisterWindowMessageW(sys::wide("TaskbarCreated").as_ptr()), Ordering::Relaxed);
        tray_add(hwnd);
        let price_ok = RegisterHotKey(hwnd, ID_PRICE, PRICE_MODS, PRICE_VK) != 0;
        if !price_ok {
            sys::log("RegisterHotKey(Ctrl+D) falhou: já em uso por outro programa?");
        }
        if RegisterHotKey(hwnd, ID_QUIT, QUIT_MODS, QUIT_VK) == 0 {
            sys::log("RegisterHotKey(Ctrl+Shift+Q) falhou");
        }
        sys::log("overlay iniciado");
        balloon(hwnd, if price_ok { BALLOON_TEXT } else { "Ctrl+D está em uso por outro programa. Use o menu da bandeja para sair." });
        // `--demo <arquivo>`: mostra o popup desse item sem depender do jogo (teste visual).
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--demo")
            && let Some(Ok(t)) = args.get(i + 1).map(std::fs::read_to_string)
        {
            let d = data::current();
            let r = view::evaluate(&t, d.cache.as_deref(), d.names.as_deref(), exc_core::economy::now_secs()).ok().map(|r| (t, r));
            present(hwnd, r, d);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        sys::log("overlay encerrado");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Latência de parse + tradução + lookup com os dados reais do disco (cache e nomes já baixados).
    #[test]
    #[ignore = "usa %LOCALAPPDATA%\\ExileCodex\\cache; rode com --ignored --nocapture"]
    fn real_data_latency() {
        data::load_from_disk();
        let d = data::current();
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/items");
        for f in ["real_ptbr_currency.txt", "real_ptbr_unique_helmet.txt", "real_ptbr_rare_dagger.txt"] {
            let t = std::fs::read_to_string(base.join(f)).unwrap();
            let n = 2000;
            let t0 = Instant::now();
            let mut r = None;
            for _ in 0..n {
                r = Some(view::evaluate(&t, d.cache.as_deref(), d.names.as_deref(), exc_core::economy::now_secs()).unwrap());
            }
            let per = t0.elapsed() / n;
            let r = r.unwrap();
            println!("{f}: {per:?}/item -> {:?}", r.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>());
        }
    }
}

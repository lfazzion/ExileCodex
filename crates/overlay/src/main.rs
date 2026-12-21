//! exc-overlay: preço de item por atalho global, lendo só o texto copiado pelo jogo (Ctrl+Alt+C).
//! Nunca toca na memória do jogo. Uma tecla = uma ação = uma cópia = uma leitura da área de transferência;
//! sem timers nem laços que enviem entrada ao jogo e sem movimento automático do mouse.
//!
//! Win32 puro via `windows-sys`: sem runtime, sem janela de console, sem fila de eventos além do
//! `GetMessage` (CPU ociosa = 0; o único timer só existe enquanto o popup está visível).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod data;
mod history;
mod maps;
mod model;
mod mouse;
mod rare;
mod sys;
mod view;

use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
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

use exc_core::item;

use view::{Line, Style};

// ---------- configuração (constantes) ----------
/// Só age quando a janela em primeiro plano começa com este título.
const GAME_TITLE: &str = "Path of Exile 2";
/// Sair: Ctrl+Shift+Q.
const QUIT_MODS: u32 = MOD_CONTROL | MOD_SHIFT;
const QUIT_VK: u32 = sys::VK_Q as u32;
/// Espera máxima pela cópia do jogo (uma única cópia por toque).
const COPY_WAIT: Duration = Duration::from_millis(150);
/// Tempo máximo sem atualização do conteúdo (a chegada do trade zera a contagem).
const POPUP_LIFETIME: Duration = Duration::from_secs(20);
/// Segundo toque no mesmo item dentro disto força a consulta nova.
const FORCE_WINDOW: Duration = Duration::from_secs(4);
/// Fecha se o mouse andar mais que isto (px a 96 dpi) de onde o popup abriu.
const MOVE_CLOSE_PX: i32 = 400;
const ALPHA: u8 = 235;
const FONT_PT: i32 = 11;
const MAX_TEXT_W: i32 = 520; // px a 96 dpi

const ID_PRICE: i32 = 1;
const ID_QUIT: i32 = 2;
const ID_HISTORY: i32 = 3;
const TIMER_POLL: usize = 1;
/// Um timer por atalho (`TIMER_REHOOK + id`): religa o atalho depois de devolver a tecla ao app.
const TIMER_REHOOK: usize = 10;
const WM_RARE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
/// Enviada por uma segunda instância: mostra o aviso de novo.
const WM_BALLOON: u32 = WM_APP + 3;
/// O histórico mudou: atualiza a lista se estiver aberta.
const WM_HISTORY: u32 = WM_APP + 4;
/// Clique do meio com modificador (vindo do gancho do mouse); wparam = ação.
const WM_MOUSE_ACT: u32 = WM_APP + 5;
/// O contador da coleta de dados mudou: atualiza a dica da bandeja.
const WM_SEED: u32 = WM_APP + 6;
const TRAY_ID: u32 = 1;
const CMD_REFRESH: usize = 101;
const CMD_LOG: usize = 102;
const CMD_QUIT: usize = 103;
const CMD_HISTORY: usize = 104;
const CMD_CLEAR: usize = 105;
const CMD_SEED: usize = 106;
const CMD_MAPS: usize = 107;
const BALLOON_TITLE: &str = "ExileCodex ativo";

static CFG: OnceLock<config::Config> = OnceLock::new();

fn cfg() -> &'static config::Config {
    CFG.get_or_init(config::Config::default)
}

fn tip_text() -> String {
    let c = cfg();
    let short = |k: &Option<config::Key>, m: &Option<config::Mouse>| match (k, m) {
        (Some(k), _) => k.label.clone(),
        (None, Some(m)) => m.label(),
        _ => "-".into(),
    };
    format!(
        "ExileCodex \u{2014} {} preço \u{b7} {} histórico{}",
        short(&c.price_key, &c.price_mouse),
        short(&c.history_key, &c.history_mouse),
        model::seed_tip()
    )
}

fn balloon_text() -> String {
    let c = cfg();
    format!(
        "Preço: {}. Histórico: {}. Ctrl+Shift+Q fecha.",
        config::describe(&c.price_key, &c.price_mouse),
        config::describe(&c.history_key, &c.history_mouse)
    )
}

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);

static GEN: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Resultado de preço de um item.
    Price,
    /// Lista do histórico.
    List,
}

struct Ui {
    mode: Cell<Mode>,
    /// Último toque na tecla de preço (hash do item, instante): o segundo toque força a consulta nova.
    last_press: RefCell<Option<(String, Instant)>>,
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
        mode: Cell::new(Mode::Price),
        last_press: RefCell::new(None),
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

/// Mede, posiciona e mostra o popup sem ativá-lo. `keep_pos`: atualização do mesmo popup (trade ou lista).
fn show(hwnd: HWND, lines: Vec<Line>, keep_pos: bool, mode: Mode) {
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
        ui.mode.set(mode);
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
/// A lista do histórico só fecha com Esc (ou pela tecla, ou clicando nela).
fn poll(hwnd: HWND) {
    let (open, origin, opened, dpi, mode) = UI.with(|u| (u.visible.get(), u.origin.get(), u.opened.get(), u.dpi.get(), u.mode.get()));
    if !open {
        hide(hwnd);
        return;
    }
    let mut cp = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut cp) };
    let lim = MOVE_CLOSE_PX * dpi as i32 / 96;
    let (dx, dy) = (cp.x - origin.x, cp.y - origin.y);
    let far = mode == Mode::Price && dx * dx + dy * dy > lim * lim;
    let old = mode == Mode::Price && opened.is_some_and(|t| t.elapsed() > POPUP_LIFETIME);
    if sys::is_down(sys::VK_ESC) || far || old {
        hide(hwnd);
    }
}

/// Uma cópia (Ctrl+Alt+C) e uma leitura da área de transferência por toque. Sem segunda tentativa.
fn copy_text() -> Option<String> {
    let before = sys::seq();
    sys::copy_advanced();
    let t0 = Instant::now();
    while sys::seq() == before && t0.elapsed() < COPY_WAIT {
        std::thread::sleep(Duration::from_millis(2));
    }
    if sys::seq() == before {
        sys::log(&format!("copiar: área de transferência não mudou em {COPY_WAIT:?}"));
        return None;
    }
    let got = sys::get_text();
    if got.is_none() {
        sys::log("área de transferência mudou mas sem texto");
    }
    got
}

fn msg_lines(title: &str, hint: &str) -> Vec<Line> {
    vec![Line { text: title.into(), style: Style::Warn }, Line { text: hint.into(), style: Style::Dim }]
}

/// Tecla do jogo (preço ou histórico): age só com o jogo em foco; fora dele devolve a tecla ao app.
fn game_key(hwnd: HWND, id: i32, act: fn(HWND)) {
    if sys::game_is_foreground(GAME_TITLE) {
        act(hwnd);
        return;
    }
    let Some(k) = key_for(id) else { return };
    sys::log(&format!("{}: fora do jogo ({:?}), tecla devolvida", k.label, sys::foreground_title()));
    // O atalho fica solto por um instante (o SendInput é assíncrono; religar já faria a própria
    // tecla disparar de novo).
    unsafe { UnregisterHotKey(hwnd, id) };
    sys::chord(&key_chord(k));
    unsafe { SetTimer(hwnd, TIMER_REHOOK + id as usize, 80, None) };
}

fn key_for(id: i32) -> Option<&'static config::Key> {
    match id {
        ID_PRICE => cfg().price_key.as_ref(),
        ID_HISTORY => cfg().history_key.as_ref(),
        _ => None,
    }
}

fn key_chord(k: &config::Key) -> Vec<u16> {
    let mut v = Vec::with_capacity(4);
    if k.mods & MOD_CONTROL != 0 {
        v.push(sys::CTRL);
    }
    if k.mods & MOD_ALT != 0 {
        v.push(sys::ALT);
    }
    if k.mods & MOD_SHIFT != 0 {
        v.push(VK_SHIFT);
    }
    v.push(k.vk as u16);
    v
}

fn price_label() -> String {
    cfg().price_key.as_ref().map(|k| k.label.clone()).or_else(|| cfg().price_mouse.map(|m| m.label())).unwrap_or_else(|| "a tecla de preço".into())
}

fn on_price(hwnd: HWND) {
    sys::log("preço: toque no jogo");
    model::note_f2();
    let d = data::current();
    let prev = sys::snapshot();
    let text = copy_text();
    sys::restore(prev);

    let Some(text) = text else {
        return present_msg(hwnd, msg_lines("Nenhum item copiado", "aponte o mouse para um item e tente de novo"));
    };
    match view::evaluate(&text, d.cache.as_deref(), d.names.as_deref(), exc_core::economy::now_secs()) {
        Ok(reply) => present(hwnd, text, reply, d),
        Err(e) => {
            sys::log(&format!("item não reconhecido: {e:#}"));
            present_msg(hwnd, msg_lines("não reconheci o item", "aponte para um item do jogo e tente de novo"));
        }
    }
}

fn present_msg(hwnd: HWND, lines: Vec<Line>) {
    GEN.fetch_add(1, Ordering::SeqCst);
    show(hwnd, lines, false, Mode::Price);
}

fn title_of(it: &item::Item) -> String {
    match (it.name, it.base_type) {
        (Some(n), b) if !b.is_empty() && n != b => format!("{n} ({b})"),
        (Some(n), _) => n.to_string(),
        (None, b) => b.to_string(),
    }
}

/// O segundo toque no mesmo item em até `FORCE_WINDOW` (e sem consulta em andamento) força a consulta nova.
fn register_press(hex: &str) -> bool {
    UI.with(|u| {
        let prev = u.last_press.borrow_mut().take();
        let recent = prev.is_some_and(|(h, t)| h == hex && t.elapsed() < FORCE_WINDOW);
        let forced = recent && !history::is_pending(hex);
        *u.last_press.borrow_mut() = if forced { None } else { Some((hex.to_string(), Instant::now())) };
        forced
    })
}

/// Item com preço no poe.ninja: grava no histórico (o valor é recalculado a cada consulta).
fn record_ninja(hex: &str, text: &str, d: &data::Data, lines: &[Line]) {
    let Ok(it) = item::parse(text) else { return };
    let Some(cache) = d.cache.as_deref() else { return };
    let names = if it.lang == item::Lang::PtBr { d.names.as_deref() } else { None };
    let Some((_, unit)) = exc_core::advisor::ninja_unit(cache, names, &it) else { return };
    let qty = it.stack_size.map(|(n, _)| n).unwrap_or(1).max(1) as f64;
    let divine = unit * qty;
    let exalted = cache.to_exalted(divine);
    history::finish(history::Rec {
        h: hex.to_string(),
        title: title_of(&it),
        text: text.to_string(),
        ts: 0,
        verdict: history::verdict_for(Some(exalted), false).into(),
        divine: Some(divine),
        exalted: Some(exalted),
        source: "ninja".into(),
        note: String::new(),
        url: None,
        popup: history::lines_to_popup(lines),
    });
}

/// Mostra a resposta e, se couber, decide entre histórico, triagem local e consulta de trade.
fn present(hwnd: HWND, text: String, reply: view::Reply, d: data::Data) {
    let generation = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let hex = history::hex(history::hash_text(&text));
    let forced = register_press(&hex);
    let key = price_label();

    if !reply.wants_trade {
        record_ninja(&hex, &text, &d, &reply.lines);
        notify_history(hwnd as usize);
        return show(hwnd, reply.lines, false, Mode::Price);
    }

    // Tudo menos o marcador final é o cabeçalho que o resultado do trade completa.
    let mut hdr = reply.lines[..reply.lines.len() - 1].to_vec();
    let parsed = item::parse(&text).ok();
    let title = parsed.as_ref().map(title_of).unwrap_or_else(|| hdr.first().map(|l| l.text.clone()).unwrap_or_default());

    // Já consultado: resposta na hora, sem trade (a menos que seja o segundo toque).
    if !forced {
        if let Some(rec) = history::reusable(&hex) {
            let age = exc_core::economy::now_secs().saturating_sub(rec.ts);
            let mut lines = history::popup_to_lines(&rec.popup);
            lines.push(Line { text: format!("do histórico, {} \u{b7} {key} de novo em 4 s atualiza", history::fmt_age(age)), style: Style::Dim });
            return show(hwnd, lines, false, Mode::Price);
        }
    }

    // Triagem local de raros e mágicos: o que é lixo nem chega ao trade.
    if let Some(it) = parsed.as_ref().filter(|it| matches!(it.rarity, item::Rarity::Rare | item::Rarity::Magic)) {
        let tr = exc_core::triage::triage(it);
        if tr.verdict == exc_core::triage::Verdict::Lixo && !forced {
            hdr.push(Line { text: format!("provável LIXO ({})", tr.reason), style: Style::Warn });
            hdr.push(Line { text: format!("{key} de novo em 4 s: forçar trade"), style: Style::Dim });
            history::finish(history::Rec {
                h: hex,
                title,
                text,
                ts: 0,
                verdict: history::V_JUNK.into(),
                divine: None,
                exalted: None,
                source: "triagem".into(),
                note: tr.reason,
                url: None,
                popup: history::lines_to_popup(&hdr),
            });
            notify_history(hwnd as usize);
            return show(hwnd, hdr, false, Mode::Price);
        }
        let note = if tr.verdict == exc_core::triage::Verdict::Lixo {
            "triagem: lixo (forçado, consultando trade)".to_string()
        } else {
            format!("triagem: {} ({})", tr.verdict.label(), tr.reason)
        };
        hdr.push(Line { text: note, style: Style::Dim });
    }

    history::begin(&hex, &title, &text);
    notify_history(hwnd as usize);
    UI.with(|u| *u.header.borrow_mut() = hdr.clone());
    let job = rare::Job { text, data: d, generation, hwnd: hwnd as usize, hash: hex, title, header: hdr.clone(), fresh: forced };
    rare::submit(job, deliver);
    hdr.push(Line { text: if forced { "atualizando no trade\u{2026}".into() } else { "consultando trade\u{2026}".into() }, style: Style::Dim });
    show(hwnd, hdr, false, Mode::Price);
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

/// Avisa a janela de que o histórico mudou (qualquer thread).
fn notify_history(hwnd: usize) {
    unsafe { PostMessageW(hwnd as HWND, WM_HISTORY, 0, 0) };
}

fn on_rare_result(hwnd: HWND, generation: u64, lines: Vec<Line>) {
    if generation != GEN.load(Ordering::SeqCst) || !UI.with(|u| u.visible.get() && u.mode.get() == Mode::Price) {
        return;
    }
    let mut all = UI.with(|u| u.header.borrow().clone());
    all.extend(lines);
    show(hwnd, all, true, Mode::Price);
}

/// Tecla do histórico: mostra ou esconde a lista. Não copia nada nem toca no jogo.
fn on_history(hwnd: HWND) {
    if UI.with(|u| u.visible.get() && u.mode.get() == Mode::List) {
        hide(hwnd);
        return;
    }
    GEN.fetch_add(1, Ordering::SeqCst); // resultado de preço atrasado não deve cobrir a lista
    show(hwnd, history::list_lines(), false, Mode::List);
}

fn on_history_changed(hwnd: HWND) {
    if UI.with(|u| u.visible.get() && u.mode.get() == Mode::List) {
        show(hwnd, history::list_lines(), true, Mode::List);
    }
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
    copy_wide(&mut n.szTip, &tip_text());
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &n) };
    sys::log(&format!("bandeja: ícone adicionado, ok={ok}"));
}

/// Atualiza só a dica (tooltip) do ícone.
fn tray_tip(hwnd: HWND) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_TIP;
    copy_wide(&mut n.szTip, &tip_text());
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &n) };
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
        AppendMenuW(m, MF_STRING, CMD_HISTORY, sys::wide(&format!("Ver histórico ({})", history::len())).as_ptr());
        AppendMenuW(m, MF_STRING, CMD_CLEAR, sys::wide("Limpar histórico").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        AppendMenuW(m, MF_STRING, CMD_MAPS, sys::wide("Tempo de mapas").as_ptr());
        AppendMenuW(m, MF_STRING, CMD_REFRESH, sys::wide("Atualizar preços agora").as_ptr());
        let seed_flags = if model::seed_on() { MF_STRING | MF_CHECKED } else { MF_STRING };
        AppendMenuW(m, seed_flags, CMD_SEED, sys::wide("Coletar dados de preço (segundo plano)").as_ptr());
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
        CMD_SEED => {
            let on = !model::seed_on();
            model::set_seed(on);
            if let Err(e) = config::save_seed(on) {
                sys::log(&format!("config: não consegui gravar seed: {e}"));
            }
            sys::log(&format!("coleta de dados de preço: {}", if on { "ligada" } else { "desligada" }));
            tray_tip(hwnd);
            balloon(
                hwnd,
                if on { "Coleta de dados de preço ligada: poucas buscas por minuto, pausa quando você consulta." } else { "Coleta de dados de preço desligada." },
            );
        }
        CMD_HISTORY => on_history(hwnd),
        CMD_MAPS => {
            GEN.fetch_add(1, Ordering::SeqCst);
            show(hwnd, maps::popup_lines(), false, Mode::List);
        }
        CMD_CLEAR => {
            history::clear();
            on_history_changed(hwnd);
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
                ID_PRICE => game_key(hwnd, ID_PRICE, on_price),
                ID_HISTORY => game_key(hwnd, ID_HISTORY, on_history),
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
                t if t > TIMER_REHOOK => unsafe {
                    KillTimer(hwnd, t);
                    if let Some(k) = key_for((t - TIMER_REHOOK) as i32) {
                        RegisterHotKey(hwnd, (t - TIMER_REHOOK) as i32, k.mods | MOD_NOREPEAT, k.vk);
                    }
                },
                _ => {}
            }
            0
        }
        WM_MOUSE_ACT => {
            match wp {
                mouse::ACT_PRICE => on_price(hwnd),
                mouse::ACT_HISTORY => on_history(hwnd),
                _ => {}
            }
            0
        }
        WM_HISTORY => {
            on_history_changed(hwnd);
            0
        }
        WM_SEED => {
            tray_tip(hwnd);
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
            balloon(hwnd, &balloon_text());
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
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            hide(hwnd);
            0
        }
        WM_MOUSEACTIVATE => 3, // MA_NOACTIVATE
        WM_DESTROY => {
            mouse::uninstall();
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

        let _ = CFG.set(config::load());
        history::load();
        data::load_from_disk();
        data::spawn_refresher();
        maps::spawn(cfg().client_log.clone());

        let hinst = GetModuleHandleW(null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);

        let title = sys::wide("ExileCodex Overlay");
        // Topmost, fora do Alt+Tab, nunca ativa; clicar no popup o fecha (sem tirar o foco do jogo).
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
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
        rare::init_notify(hwnd as usize, notify_history);
        model::init(hwnd as usize, WM_SEED, cfg().seed);

        TASKBAR_CREATED.store(RegisterWindowMessageW(sys::wide("TaskbarCreated").as_ptr()), Ordering::Relaxed);
        tray_add(hwnd);
        // Teste visual sem tocar nas teclas do usuário: EXC_OVERLAY_NO_INPUT=1 pula atalhos e gancho.
        let no_input = std::env::var_os("EXC_OVERLAY_NO_INPUT").is_some();
        let c = cfg();
        let mut failed: Vec<String> = Vec::new();
        if !no_input {
            for (id, key) in [(ID_PRICE, &c.price_key), (ID_HISTORY, &c.history_key)] {
                if let Some(k) = key {
                    if RegisterHotKey(hwnd, id, k.mods | MOD_NOREPEAT, k.vk) == 0 {
                        sys::log(&format!("RegisterHotKey({}) falhou: já em uso por outro programa?", k.label));
                        failed.push(k.label.clone());
                    }
                }
            }
            if RegisterHotKey(hwnd, ID_QUIT, QUIT_MODS, QUIT_VK) == 0 {
                sys::log("RegisterHotKey(Ctrl+Shift+Q) falhou");
            }
            if mouse::install(hwnd, WM_MOUSE_ACT, GAME_TITLE, c.price_mouse, c.history_mouse) {
                sys::log("gancho do mouse instalado");
            } else if c.price_mouse.is_some() || c.history_mouse.is_some() {
                sys::log("gancho do mouse falhou");
            }
        }
        sys::log(&format!("overlay iniciado: preço = {}, histórico = {}", config::describe(&c.price_key, &c.price_mouse), config::describe(&c.history_key, &c.history_mouse)));
        if failed.is_empty() {
            balloon(hwnd, &balloon_text());
        } else {
            balloon(hwnd, &format!("Atalho em uso por outro programa: {}. Mude em config.toml. Use o menu da bandeja para sair.", failed.join(", ")));
        }
        // `--demo <arquivo>`: mostra o popup desse item sem depender do jogo (teste visual).
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--demo")
            && let Some(Ok(t)) = args.get(i + 1).map(std::fs::read_to_string)
        {
            let d = data::current();
            match view::evaluate(&t, d.cache.as_deref(), d.names.as_deref(), exc_core::economy::now_secs()) {
                Ok(r) => present(hwnd, t, r, d),
                Err(_) => present_msg(hwnd, msg_lines("não reconheci o item", "")),
            }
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

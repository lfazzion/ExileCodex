//! Histórico de consultas: cada resultado do preço (inclusive as atualizações do trade) fica
//! em memória e em `%LOCALAPPDATA%\ExileCodex\history.json` (últimos 200, um por item: a chave é
//! o hash do texto copiado e o resultado mais recente vence).
//!
//! Serve a três coisas: reexibir na hora um item já consultado (sem nova chamada ao trade), a
//! janela de lista (tecla do histórico) e `exc advise sell` sem arquivo, que lê os textos daqui.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use exc_core::advisor::SellOpts;
use exc_core::economy::now_secs;
use serde::{Deserialize, Serialize};

use crate::view::{Line, Style, fmt_num};

pub const MAX_ENTRIES: usize = 200;
/// Resultado de trade/triagem mais velho que isto não é reaproveitado.
pub const MAX_AGE_SECS: u64 = 6 * 3600;
/// Máximo de linhas de item na janela da lista.
const MAX_ROWS: usize = 22;

pub const V_SELL: &str = "VENDER";
pub const V_KEEP: &str = "GUARDAR";
pub const V_JUNK: &str = "LIXO";
pub const V_UNKNOWN: &str = "?";

/// Mínimo (em exalted) para valer vender: o mesmo do `exc advise sell`.
pub fn min_sell_ex() -> f64 {
    SellOpts::default().min_sell_ex
}

/// Veredito pelo valor: `junk` (triagem local) força LIXO.
pub fn verdict_for(exalted: Option<f64>, junk: bool) -> &'static str {
    match exalted {
        _ if junk => V_JUNK,
        Some(x) if x >= min_sell_ex() => V_SELL,
        Some(_) => V_JUNK,
        None => V_UNKNOWN,
    }
}

/// Resultado de uma consulta (também é o formato gravado em disco).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rec {
    /// Hash do texto copiado, em hexadecimal.
    pub h: String,
    pub title: String,
    /// Texto copiado do jogo (lido por `exc advise sell`).
    pub text: String,
    pub ts: u64,
    pub verdict: String,
    pub divine: Option<f64>,
    pub exalted: Option<f64>,
    /// "ninja" | "trade" | "cache" | "triagem"
    pub source: String,
    pub note: String,
    pub url: Option<String>,
    /// Linhas do popup (estilo, texto), para reexibir igual.
    pub popup: Vec<(u8, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    Pricing,
    Waiting(u64),
}

#[derive(Clone)]
struct Entry {
    rec: Rec,
    status: Status,
}

struct State {
    entries: Vec<Entry>,
}

static STATE: Mutex<State> = Mutex::new(State { entries: Vec::new() });

fn lock() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn dir() -> PathBuf {
    if cfg!(test) {
        // Testes nunca tocam no histórico real do usuário.
        return std::env::temp_dir().join(format!("exc_history_test_{}", std::process::id()));
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    base.join("ExileCodex")
}

pub fn hash_text(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub fn hex(h: u64) -> String {
    format!("{h:016x}")
}

pub fn lines_to_popup(lines: &[Line]) -> Vec<(u8, String)> {
    lines.iter().map(|l| (l.style.as_u8(), l.text.clone())).collect()
}

pub fn popup_to_lines(p: &[(u8, String)]) -> Vec<Line> {
    p.iter().map(|(s, t)| Line { text: t.clone(), style: Style::from_u8(*s) }).collect()
}

#[derive(Serialize, Deserialize)]
struct Disk {
    v: u32,
    entries: Vec<Rec>,
}

fn persist(s: &State) {
    let recs: Vec<Rec> = s.entries.iter().filter(|e| e.rec.ts > 0).map(|e| e.rec.clone()).collect();
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    if let Ok(b) = serde_json::to_vec(&Disk { v: 1, entries: recs }) {
        let tmp = d.join("history.json.tmp");
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, d.join("history.json"));
        }
    }
}

/// Lê o histórico gravado (na inicialização).
pub fn load() {
    let Ok(b) = std::fs::read(dir().join("history.json")) else { return };
    let Ok(d) = serde_json::from_slice::<Disk>(&b) else { return };
    let mut s = lock();
    s.entries = d.entries.into_iter().map(|rec| Entry { rec, status: Status::Done }).collect();
}

pub fn len() -> usize {
    lock().entries.len()
}

pub fn clear() {
    let mut s = lock();
    s.entries.clear();
    persist(&s);
}

fn trim(s: &mut State) {
    while s.entries.len() > MAX_ENTRIES {
        // Remove o mais antigo que não está em consulta.
        let Some(i) = s.entries.iter().enumerate().filter(|(_, e)| e.status == Status::Done).min_by_key(|(_, e)| e.rec.ts).map(|(i, _)| i) else {
            break;
        };
        s.entries.remove(i);
    }
}

/// Marca o item como "consultando" (cria a entrada se não existe; mantém o resultado anterior).
pub fn begin(h: &str, title: &str, text: &str) {
    let mut s = lock();
    match s.entries.iter_mut().find(|e| e.rec.h == h) {
        Some(e) => e.status = Status::Pricing,
        None => {
            let rec = Rec {
                h: h.into(),
                title: title.into(),
                text: text.into(),
                ts: 0,
                verdict: V_UNKNOWN.into(),
                divine: None,
                exalted: None,
                source: String::new(),
                note: String::new(),
                url: None,
                popup: Vec::new(),
            };
            s.entries.push(Entry { rec, status: Status::Pricing });
            trim(&mut s);
        }
    }
}

/// Espera do limite de requisições do trade.
pub fn set_waiting(h: &str, secs: u64) {
    if let Some(e) = lock().entries.iter_mut().find(|e| e.rec.h == h) {
        e.status = Status::Waiting(secs);
    }
}

/// A consulta falhou: remove a entrada sem resultado, ou volta ao resultado anterior.
pub fn abort(h: &str) {
    let mut s = lock();
    if let Some(i) = s.entries.iter().position(|e| e.rec.h == h) {
        if s.entries[i].rec.ts == 0 {
            s.entries.remove(i);
        } else {
            s.entries[i].status = Status::Done;
        }
    }
}

/// Grava o resultado (substitui a entrada do mesmo item).
pub fn finish(mut rec: Rec) {
    rec.ts = now_secs();
    let mut s = lock();
    match s.entries.iter_mut().find(|e| e.rec.h == rec.h) {
        Some(e) => *e = Entry { rec, status: Status::Done },
        None => {
            s.entries.push(Entry { rec, status: Status::Done });
            trim(&mut s);
        }
    }
    persist(&s);
}

/// Resultado pronto e ainda válido (não é "ninja": esses são recalculados na hora).
pub fn reusable(h: &str) -> Option<Rec> {
    let s = lock();
    let e = s.entries.iter().find(|e| e.rec.h == h)?;
    let fresh = now_secs().saturating_sub(e.rec.ts) <= MAX_AGE_SECS;
    (e.rec.ts > 0 && e.status == Status::Done && e.rec.source != "ninja" && !e.rec.popup.is_empty() && fresh).then(|| e.rec.clone())
}

pub fn is_pending(h: &str) -> bool {
    lock().entries.iter().any(|e| e.rec.h == h && e.status != Status::Done)
}

/// "há 5 min", "há 2 h".
pub fn fmt_age(secs: u64) -> String {
    if secs < 90 {
        "agora há pouco".into()
    } else if secs < 5400 {
        format!("há {} min", (secs + 30) / 60)
    } else {
        format!("há {} h", (secs + 1800) / 3600)
    }
}

fn short_age(secs: u64) -> String {
    if secs < 90 {
        "agora".into()
    } else if secs < 5400 {
        format!("{}min", (secs + 30) / 60)
    } else {
        format!("{}h", (secs + 1800) / 3600)
    }
}

/// Textos dos itens do histórico (mais valiosos primeiro) para o `exc advise sell`.
#[cfg(test)]
pub fn texts() -> Vec<String> {
    lock().entries.iter().map(|e| e.rec.text.clone()).collect()
}

/// Linhas da janela da lista (pura sobre o estado; chamada na thread da UI).
pub fn list_lines() -> Vec<Line> {
    let s = lock();
    let l = |style, t: String| Line { text: t, style };
    let mut out = Vec::new();
    if s.entries.is_empty() {
        out.push(l(Style::Title, "Histórico vazio".into()));
        out.push(l(Style::Dim, "consulte itens com a tecla de preço".into()));
        return out;
    }
    let now = now_secs();
    let n = s.entries.len();
    out.push(l(Style::Title, format!("Histórico: {n} itens")));

    let mut shown = 0usize;
    // Em consulta primeiro (é o que o usuário está esperando).
    for e in s.entries.iter().filter(|e| e.status != Status::Done) {
        if shown >= MAX_ROWS {
            break;
        }
        shown += 1;
        let (style, what) = match e.status {
            Status::Waiting(w) => (Style::Warn, format!("aguardando limite ({w}s)")),
            _ => (Style::Sub, "consultando\u{2026}".to_string()),
        };
        out.push(l(style, format!("{what}  {}", e.rec.title)));
    }
    let mut done: Vec<&Entry> = s.entries.iter().filter(|e| e.status == Status::Done && e.rec.ts > 0).collect();
    done.sort_by(|a, b| b.rec.divine.unwrap_or(-1.0).total_cmp(&a.rec.divine.unwrap_or(-1.0)).then(b.rec.ts.cmp(&a.rec.ts)));
    for e in &done {
        if shown >= MAX_ROWS {
            break;
        }
        shown += 1;
        let r = &e.rec;
        let style = match r.verdict.as_str() {
            V_SELL => Style::Value,
            V_KEEP => Style::Title,
            V_JUNK => Style::Dim,
            _ => Style::Warn,
        };
        let val = match r.exalted {
            Some(x) => fmt_num(x, "ex"),
            None => "-".into(),
        };
        out.push(l(
            style,
            format!("{:<7} {val:>9}  {}  \u{b7} {} \u{b7} {}", r.verdict, r.title, short_age(now.saturating_sub(r.ts)), r.source),
        ));
    }
    if n > shown {
        out.push(l(Style::Dim, format!("\u{2026} e mais {}", n - shown)));
    }
    let sell: Vec<&Rec> = s.entries.iter().filter(|e| e.status == Status::Done && e.rec.verdict == V_SELL).map(|e| &e.rec).collect();
    let ex: f64 = sell.iter().filter_map(|r| r.exalted).sum();
    let div: f64 = sell.iter().filter_map(|r| r.divine).sum();
    out.push(l(Style::Value, format!("vender: {} itens = {}  \u{b7}  {}", sell.len(), fmt_num(ex, "ex"), fmt_num(div, "div"))));
    out.push(l(Style::Dim, "Esc ou a tecla do histórico fecha".into()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(h: &str, title: &str, ex: Option<f64>, source: &str) -> Rec {
        Rec {
            h: h.into(),
            title: title.into(),
            text: format!("Item Class: Daggers\nRarity: Rare\n{title}\nBase\n"),
            ts: 0,
            verdict: verdict_for(ex, false).into(),
            divine: ex.map(|x| x / 200.0),
            exalted: ex,
            source: source.into(),
            note: String::new(),
            url: None,
            popup: vec![(Style::Title.as_u8(), title.into()), (Style::Value.as_u8(), "x".into())],
        }
    }

    #[test]
    fn verdicts() {
        assert_eq!(verdict_for(Some(5.0), false), V_SELL);
        assert_eq!(verdict_for(Some(4.9), false), V_JUNK);
        assert_eq!(verdict_for(None, false), V_UNKNOWN);
        assert_eq!(verdict_for(Some(500.0), true), V_JUNK);
    }

    #[test]
    fn history_lifecycle() {
        // Estado global: um único teste o usa.
        clear();
        assert_eq!(list_lines()[0].text, "Histórico vazio");
        finish(rec("a", "Barato", Some(2.0), "trade"));
        finish(rec("b", "Caro", Some(40.0), "trade"));
        finish(rec("n", "Moeda", Some(10.0), "ninja"));
        begin("c", "Pendente", "Item Class: Rings\nRarity: Rare\nP\nQ\n");
        set_waiting("c", 7);
        assert!(is_pending("c"));
        assert_eq!(len(), 4);

        let l = list_lines();
        assert_eq!(l[0].text, "Histórico: 4 itens");
        assert_eq!(l[1].text, "aguardando limite (7s)  Pendente");
        assert!(l[2].text.starts_with("VENDER") && l[2].text.contains("Caro"), "{l:?}");
        assert!(l[3].text.contains("Moeda"), "{l:?}");
        assert!(l[4].text.starts_with("LIXO") && l[4].text.contains("Barato"), "{l:?}");
        assert!(l.iter().any(|x| x.text.starts_with("vender: 2 itens = 50,0 ex")), "{l:?}");

        // Reaproveitamento: trade sim, ninja não, pendente sem resultado não.
        assert!(reusable("b").is_some());
        assert!(reusable("n").is_none());
        assert!(reusable("c").is_none());
        // Falha na consulta: entrada nova some; entrada antiga volta ao resultado.
        abort("c");
        assert_eq!(len(), 3);
        begin("b", "Caro", "x");
        assert!(reusable("b").is_none());
        abort("b");
        assert!(reusable("b").is_some());

        // Mesmo item: o resultado mais novo substitui (sem duplicar).
        finish(rec("b", "Caro", Some(80.0), "trade"));
        assert_eq!(len(), 3);
        assert_eq!(texts().len(), 3);

        // Persistência: recarregar do disco devolve as entradas.
        lock().entries.clear();
        load();
        assert_eq!(len(), 3);
        clear();
        assert_eq!(len(), 0);
    }

    #[test]
    fn cap_and_popup_roundtrip() {
        let lines = vec![Line { text: "a".into(), style: Style::Warn }, Line { text: "b".into(), style: Style::Dim }];
        assert_eq!(popup_to_lines(&lines_to_popup(&lines)), lines);
        assert_eq!(fmt_age(30), "agora há pouco");
        assert_eq!(fmt_age(600), "há 10 min");
        assert_eq!(hex(255), "00000000000000ff");
    }
}

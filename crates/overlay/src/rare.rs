//! Thread do trade: precificação de raros, mágicos e bases (`exc_core::trade`).
//!
//! Uma única thread de trabalho mantém vivo o `TradeClient` (stats em memória + estado do limite
//! de requisições) e recebe tarefas por canal. O popup abre na hora com "consultando trade…";
//! quando a thread termina, `deliver` posta o resultado para a janela, que troca o marcador.
//! A chamada pode bloquear (até ~90 s no limite de requisições, ~3 s normalmente), por isso
//! nunca roda na thread da UI. Tarefas já superadas por uma tecla mais nova são puladas.
//! Cada resultado também vai para o histórico (`history.rs`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};

use anyhow::Result;
use exc_core::item::{self, Lang};
use exc_core::pricemodel::{Assessment, assess};
use exc_core::trade::{Rates, TradeClient, TradeEstimate, TradeOpts};

use crate::data::Data;
use crate::history::{self, Rec};
use crate::view::{Line, Style, fmt_num};

const DEFAULT_LEAGUE: &str = "Conquerors of Wraeclast";
/// Stats do trade mudam com patch: recarrega o cliente se passar de 7 dias.
const STATS_MAX_AGE_SECS: u64 = 7 * 24 * 3600;

/// id da moeda no trade -> nome no poe.ninja (para converter anúncios em divine).
const OTHER_CURRENCIES: &[(&str, &str)] = &[
    ("regal", "Regal Orb"),
    ("alch", "Orb of Alchemy"),
    ("vaal", "Vaal Orb"),
    ("annul", "Orb of Annulment"),
    ("mirror", "Mirror of Kalandra"),
    ("aug", "Orb of Augmentation"),
    ("transmute", "Orb of Transmutation"),
    ("chance", "Orb of Chance"),
    ("wisdom", "Scroll of Wisdom"),
    ("artificers", "Artificer's Orb"),
    ("fracturing-orb", "Fracturing Orb"),
];

pub struct Job {
    pub text: String,
    pub data: Data,
    pub generation: u64,
    /// Handle da janela como inteiro (HWND não é `Send`).
    pub hwnd: usize,
    /// Hash (hex) do texto: chave do histórico.
    pub hash: String,
    pub title: String,
    /// Linhas fixas do popup (sem o marcador "consultando"), guardadas junto do resultado.
    pub header: Vec<Line>,
    /// Ignora os caches do trade (segundo toque na tecla de preço).
    pub fresh: bool,
}

/// Geração mais recente pedida; tarefas mais velhas que isto são descartadas sem consultar.
static LATEST: AtomicU64 = AtomicU64::new(0);
static TX: OnceLock<Sender<(Job, fn(usize, u64, Vec<Line>))>> = OnceLock::new();
/// Aviso à janela de que o histórico mudou (a lista aberta se atualiza).
static NOTIFY: OnceLock<(usize, fn(usize))> = OnceLock::new();

pub fn init_notify(hwnd: usize, notify: fn(usize)) {
    let _ = NOTIFY.set((hwnd, notify));
}

fn notify() {
    if let Some(&(h, f)) = NOTIFY.get() {
        f(h);
    }
}

/// Enfileira a consulta. `deliver(hwnd, generation, linhas)` é chamado na thread de trabalho.
pub fn submit(job: Job, deliver: fn(usize, u64, Vec<Line>)) {
    LATEST.store(job.generation, Ordering::SeqCst);
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<(Job, fn(usize, u64, Vec<Line>))>();
        let _ = std::thread::Builder::new().name("trade".into()).spawn(move || {
            let mut client: Option<(Lang, TradeClient)> = None;
            while let Ok((job, deliver)) = rx.recv() {
                if job.generation < LATEST.load(Ordering::SeqCst) {
                    history::abort(&job.hash);
                    notify();
                    continue; // o usuário já pediu outro item
                }
                let lines = lookup(&mut client, &job, deliver).unwrap_or_else(|e| {
                    crate::sys::log(&format!("trade: {e:#}"));
                    history::abort(&job.hash);
                    notify();
                    let mut m = format!("{e:#}");
                    m.truncate(m.char_indices().nth(90).map_or(m.len(), |(i, _)| i));
                    vec![Line { text: "trade indisponível".into(), style: Style::Warn }, Line { text: m, style: Style::Dim }]
                });
                deliver(job.hwnd, job.generation, lines);
            }
        });
        tx
    });
    let _ = tx.send((job, deliver));
}

pub fn rates_from(d: &Data) -> Option<Rates> {
    let k = d.cache.as_ref().filter(|k| k.exalted_per_divine > 0.0)?;
    Some(Rates {
        exalted_per_divine: k.exalted_per_divine,
        chaos_per_divine: k.chaos_per_divine,
        others: OTHER_CURRENCIES.iter().filter_map(|(id, name)| Some((id.to_string(), k.lookup(name)?.value))).collect(),
    })
}

pub fn league_of(d: &Data) -> &str {
    d.cache.as_ref().map(|k| k.league.as_str()).filter(|l| !l.is_empty()).unwrap_or(DEFAULT_LEAGUE)
}

fn lookup(client: &mut Option<(Lang, TradeClient)>, job: &Job, deliver: fn(usize, u64, Vec<Line>)) -> Result<Vec<Line>> {
    let (text, d) = (job.text.as_str(), &job.data);
    let it = item::parse(text)?;
    let stale = client.as_ref().is_some_and(|(l, c)| {
        *l != it.lang || exc_core::economy::now_secs().saturating_sub(c.stats.fetched_at) > STATS_MAX_AGE_SECS
    });
    if stale {
        *client = None;
    }
    if client.is_none() {
        *client = Some((it.lang, TradeClient::new(it.lang)?));
    }
    let c = &mut client.as_mut().expect("criado acima").1;
    let league = league_of(d);
    let rates = rates_from(d);
    let opts = TradeOpts { rates: rates.clone(), fresh: job.fresh, ..TradeOpts::default() };
    let names = if it.lang == Lang::PtBr { d.names.as_deref() } else { None };
    // Todo anúncio baixado alimenta o modelo local; raros e mágicos tentam o modelo antes do trade.
    let store = crate::model::store_for(d);
    if let Some(s) = &store {
        c.set_listing_sink(Box::new(s.sink()));
    }
    if let (Some(s), true) = (&store, matches!(it.rarity, item::Rarity::Rare | item::Rarity::Magic)) {
        let gate = crate::model::gate(&s.league());
        let guess = assess(s, &gate, &it, names, &c.stats, &opts.status);
        if let Some(a) = guess.as_ref().filter(|a| answers_instead_of_trade(a, job.fresh)) {
            let lines = format_model(a, rates.as_ref());
            history::finish(record_of_model(job, a, &lines, rates.as_ref()));
            notify();
            crate::model::maybe_recompute(s);
            return Ok(lines);
        }
        if let Some(a) = &guess {
            // Palpite fraco do modelo enquanto o trade responde.
            let mut interim = guess_lines(a, rates.as_ref());
            interim.push(Line { text: if job.fresh { "atualizando no trade\u{2026}".into() } else { "consultando trade\u{2026}".into() }, style: Style::Dim });
            deliver(job.hwnd, job.generation, interim);
        }
    }
    // Espera do limite de requisições: contagem regressiva no popup e na lista; cancela se vier item mais novo.
    let (hwnd, generation, hash) = (job.hwnd, job.generation, job.hash.clone());
    c.set_wait_hook(Some(Box::new(move |s| {
        if generation < LATEST.load(Ordering::SeqCst) {
            return false;
        }
        history::set_waiting(&hash, s);
        notify();
        deliver(hwnd, generation, vec![Line { text: format!("trade: aguardando limite ({s}s)"), style: Style::Warn }]);
        true
    })));
    let est = c.price(&it, names, league, &opts);
    c.set_wait_hook(None);
    let est = est?;
    let lines = format_estimate(&est, rates.as_ref());
    history::finish(record_of(job, &est, &lines, rates.as_ref()));
    notify();
    if let Some(s) = &store {
        crate::model::maybe_recompute(s);
    }
    Ok(lines)
}

/// Registro do histórico para um resultado do trade (pura, testável).
pub fn record_of(job: &Job, est: &TradeEstimate, lines: &[Line], rates: Option<&Rates>) -> Rec {
    let divine = est.median_divine.or(est.min_divine);
    let exalted = divine.zip(rates).map(|(d, r)| d * r.exalted_per_divine);
    let mut note = format!("{} anúncios, {} mods casados", est.total, est.matched);
    if est.similar {
        note.push_str("; item parecido");
    }
    let mut popup = job.header.clone();
    popup.extend(lines.iter().cloned());
    Rec {
        h: job.hash.clone(),
        title: job.title.clone(),
        text: job.text.clone(),
        ts: 0,
        verdict: history::verdict_for(exalted, false).into(),
        divine,
        exalted,
        source: if est.cached_age_secs.is_some() || est.similar { "cache" } else { "trade" }.into(),
        note,
        url: Some(est.url.clone()).filter(|u| !u.is_empty()),
        popup: history::lines_to_popup(&popup),
    }
}

/// O modelo só responde no lugar do trade se a confiança passa do limiar da classe (porteiro do
/// backtest) e o usuário não pediu atualização (segundo toque).
pub fn answers_instead_of_trade(a: &Assessment, fresh: bool) -> bool {
    a.trusted && !fresh
}

fn range_text(a: &Assessment, rates: Option<&Rates>) -> String {
    let x = |d: f64| match rates {
        Some(r) => fmt_num(d * r.exalted_per_divine, "ex"),
        None => fmt_num(d, "div"),
    };
    format!("faixa {}\u{2013}{}, {} parecidos", x(a.pred.low).trim_end_matches(" ex"), x(a.pred.high), a.pred.neighbors)
}

/// Resposta do modelo (confiável): valor, faixa e nota de como forçar o trade.
pub fn format_model(a: &Assessment, rates: Option<&Rates>) -> Vec<Line> {
    vec![
        Line { text: format!("modelo: ~{}", money(a.pred.divine, rates)), style: Style::Value },
        Line { text: format!("({})", range_text(a, rates)), style: Style::Sub },
        Line { text: format!("confiança {} \u{b7} a mesma tecla de novo em 4 s consulta o trade", fmt_num(a.pred.confidence as f64, "").trim()), style: Style::Dim },
    ]
}

/// Palpite do modelo quando não é confiável (aparece em cinza enquanto o trade responde).
pub fn guess_lines(a: &Assessment, rates: Option<&Rates>) -> Vec<Line> {
    let x = match rates {
        Some(r) => fmt_num(a.pred.divine * r.exalted_per_divine, "ex"),
        None => fmt_num(a.pred.divine, "div"),
    };
    vec![Line { text: format!("modelo (pouco confiável): ~{x}, {}", range_text(a, rates)), style: Style::Dim }]
}

/// Registro do histórico para uma resposta do modelo.
pub fn record_of_model(job: &Job, a: &Assessment, lines: &[Line], rates: Option<&Rates>) -> Rec {
    let exalted = rates.map(|r| a.pred.divine * r.exalted_per_divine);
    let mut popup = job.header.clone();
    popup.extend(lines.iter().cloned());
    Rec {
        h: job.hash.clone(),
        title: job.title.clone(),
        text: job.text.clone(),
        ts: 0,
        verdict: history::verdict_for(exalted, false).into(),
        divine: Some(a.pred.divine),
        exalted,
        source: "modelo".into(),
        note: a.pred.basis.clone(),
        url: None,
        popup: history::lines_to_popup(&popup),
    }
}

fn money(div: f64, rates: Option<&Rates>) -> String {
    match rates {
        Some(r) => format!("{}  \u{b7}  {}", fmt_num(div * r.exalted_per_divine, "ex"), fmt_num(div, "div")),
        None => fmt_num(div, "div"),
    }
}

/// Linhas do popup para uma estimativa do trade (pura, testável).
pub fn format_estimate(e: &TradeEstimate, rates: Option<&Rates>) -> Vec<Line> {
    let l = |style, t: String| Line { text: t, style };
    let mut out = Vec::with_capacity(5);
    match e.listings.first() {
        None => {
            out.push(l(Style::Warn, format!("sem anúncios ({} no total)", e.total)));
        }
        Some(first) => {
            let (amount, currency) = (e.min_amount.unwrap_or(first.amount), e.min_currency.clone().unwrap_or_else(|| first.currency.clone()));
            let min = match e.min_divine {
                Some(d) => format!("mín  {}", money(d, rates)),
                None => format!("mín  {} {}", fmt_num(amount, ""), currency).replace("  ", " "),
            };
            out.push(l(Style::Value, min));
            if let Some(m) = e.median_divine {
                out.push(l(Style::Sub, format!("mediana({}): {}", e.median_n, money(m, rates))));
            }
            out.push(l(Style::Dim, format!("{} anúncios \u{b7} {} mods casados, {} sem par", e.total, e.matched, e.unmatched.len())));
        }
    }
    if let Some(age) = e.cached_age_secs {
        let t = if age < 60 { "agora há pouco".to_string() } else { format!("há {} min", age / 60) };
        let what = if e.similar { "parecido, em cache" } else { "em cache" };
        out.push(l(Style::Dim, format!("{what}, {t}")));
    }
    if e.baits > 0 {
        out.push(l(Style::Dim, format!("iscas ignoradas: {}", e.baits)));
    }
    if e.outliers > 0 {
        out.push(l(Style::Dim, "valor extremo descartado: 1".into()));
    }
    if e.relaxed > 0 {
        out.push(l(Style::Warn, format!("busca afrouxada (nível {})", e.relaxed)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use exc_core::trade::Listing;
    use std::collections::HashMap;

    pub fn est_for_model() -> TradeEstimate {
        est(vec![Listing { amount: 2.0, currency: "exalted".into(), divine: Some(0.01), indexed: None, seller_online: true, instant: true }], 5)
    }

    fn est(listings: Vec<Listing>, total: u32) -> TradeEstimate {
        TradeEstimate {
            league: "L".into(),
            total,
            min_amount: listings.first().map(|x| x.amount),
            min_currency: listings.first().map(|x| x.currency.clone()),
            min_divine: listings.first().and_then(|x| x.divine),
            median_divine: listings.first().and_then(|x| x.divine).map(|d| d * 1.5),
            median_n: 3,
            matched: 3,
            unmatched: vec!["x".into()],
            ignored: 0,
            relaxed: 1,
            url: String::new(),
            query: serde_json::Value::Null,
            listings,
            warnings: vec![],
            cached_age_secs: None,
            similar: false,
            baits: 0,
            outliers: 0,
        }
    }

    fn rates() -> Rates {
        Rates { exalted_per_divine: 200.0, chaos_per_divine: 100.0, others: HashMap::new() }
    }

    #[test]
    fn with_listings() {
        let e = est(vec![Listing { amount: 2.0, currency: "divine".into(), divine: Some(2.0), indexed: None, seller_online: true, instant: false }], 40);
        let v = format_estimate(&e, Some(&rates()));
        assert_eq!(v[0].text, "mín  400 ex  \u{b7}  2,00 div");
        assert_eq!(v[1].text, "mediana(3): 600 ex  \u{b7}  3,00 div");
        assert_eq!(v[2].text, "40 anúncios \u{b7} 3 mods casados, 1 sem par");
        assert!(v[3].text.contains("afrouxada"));
    }

    #[test]
    fn cached_and_similar_labels() {
        let mut e = est(vec![Listing { amount: 1.0, currency: "divine".into(), divine: Some(1.0), indexed: None, seller_online: true, instant: false }], 4);
        e.cached_age_secs = Some(30);
        assert!(format_estimate(&e, None).iter().any(|x| x.text == "em cache, agora há pouco"));
        e.similar = true;
        e.cached_age_secs = Some(300);
        assert!(format_estimate(&e, None).iter().any(|x| x.text == "parecido, em cache, há 5 min"));
    }

    #[test]
    fn record_for_history() {
        let job = Job { text: "t".into(), data: Data::default(), generation: 1, hwnd: 0, hash: "h".into(), title: "T".into(), header: vec![Line { text: "cab".into(), style: Style::Title }], fresh: false };
        let e = est(vec![Listing { amount: 2.0, currency: "divine".into(), divine: Some(2.0), indexed: None, seller_online: true, instant: false }], 40);
        let lines = format_estimate(&e, Some(&rates()));
        let r = record_of(&job, &e, &lines, Some(&rates()));
        assert_eq!((r.divine, r.exalted), (Some(3.0), Some(600.0)));
        assert_eq!((r.verdict.as_str(), r.source.as_str()), ("VENDER", "trade"));
        assert_eq!(r.popup[0].1, "cab");
        assert!(r.popup.len() > 1);
        let mut c = e.clone();
        c.similar = true;
        assert_eq!(record_of(&job, &c, &lines, None).source, "cache");
    }

    #[test]
    fn empty_and_unknown_currency() {
        let v = format_estimate(&est(vec![], 0), None);
        assert_eq!(v[0].style, Style::Warn);
        let e = est(vec![Listing { amount: 5.0, currency: "weird".into(), divine: None, indexed: None, seller_online: false, instant: false }], 1);
        let v = format_estimate(&e, None);
        assert_eq!(v[0].text, "mín 5,00 weird");
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;
    use exc_core::pricemodel::Prediction;
    use std::collections::HashMap;

    fn pred(div: f64, conf: f32) -> Prediction {
        Prediction { divine: div, low: div * 0.6, high: div * 1.5, confidence: conf, neighbors: 12, basis: "b".into() }
    }

    fn rates() -> Rates {
        Rates { exalted_per_divine: 200.0, chaos_per_divine: 100.0, others: HashMap::new() }
    }

    #[test]
    fn model_answers_only_when_trusted_and_not_forced() {
        let trusted = Assessment { class: "accessory.ring".into(), pred: pred(0.5, 0.9), trusted: true };
        let weak = Assessment { class: "accessory.ring".into(), pred: pred(0.5, 0.99), trusted: false };
        assert!(answers_instead_of_trade(&trusted, false));
        // Segundo toque (consulta forçada) sempre vai ao trade.
        assert!(!answers_instead_of_trade(&trusted, true));
        // Sem limiar da classe (trusted = false) o modelo nunca responde, mesmo com confiança alta.
        assert!(!answers_instead_of_trade(&weak, false));
    }

    #[test]
    fn model_gate_end_to_end_without_threshold() {
        // Gate vazio (sem backtest): nenhuma classe é confiável.
        let g = exc_core::pricemodel::Gate::default();
        assert!(!g.trusts("accessory.ring", 1.0));
    }

    #[test]
    fn model_lines() {
        let a = Assessment { class: "accessory.ring".into(), pred: pred(0.5, 0.82), trusted: true };
        let v = format_model(&a, Some(&rates()));
        assert_eq!(v[0].text, "modelo: ~100 ex  \u{b7}  0,500 div");
        assert_eq!(v[1].text, "(faixa 60,0\u{2013}150 ex, 12 parecidos)");
        assert!(v[2].text.starts_with("confiança 0,820"));
        let g = guess_lines(&a, Some(&rates()));
        assert_eq!(g[0].style, Style::Dim);
        assert!(g[0].text.starts_with("modelo (pouco confiável): ~100 ex"));
    }

    #[test]
    fn baits_line_in_estimate() {
        let mut e = super::tests::est_for_model();
        e.baits = 6;
        assert!(format_estimate(&e, None).iter().any(|l| l.text == "iscas ignoradas: 6"));
    }
}

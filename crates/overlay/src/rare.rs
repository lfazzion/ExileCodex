//! Precificação de raros, mágicos e bases pelo trade2 (`exc_core::trade`).
//!
//! Uma única thread de trabalho mantém vivo o `TradeClient` (stats em memória + estado do limite
//! de requisições) e recebe tarefas por canal. O popup abre na hora com "consultando trade…";
//! quando a thread termina, `deliver` posta o resultado para a janela, que troca o marcador.
//! A chamada pode bloquear (até ~90 s no limite de requisições, ~3 s normalmente), por isso
//! nunca roda na thread da UI. Tarefas já superadas por uma tecla mais nova são puladas.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};

use anyhow::Result;
use exc_core::item::{self, Lang};
use exc_core::trade::{Rates, TradeClient, TradeEstimate, TradeOpts};

use crate::data::Data;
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
}

/// Geração mais recente pedida; tarefas mais velhas que isto são descartadas sem consultar.
static LATEST: AtomicU64 = AtomicU64::new(0);
static TX: OnceLock<Sender<Job>> = OnceLock::new();

/// Enfileira a consulta. `deliver(hwnd, generation, linhas)` é chamado na thread de trabalho.
pub fn submit(job: Job, deliver: fn(usize, u64, Vec<Line>)) {
    LATEST.store(job.generation, Ordering::SeqCst);
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let _ = std::thread::Builder::new().name("trade".into()).spawn(move || {
            let mut client: Option<(Lang, TradeClient)> = None;
            while let Ok(job) = rx.recv() {
                if job.generation < LATEST.load(Ordering::SeqCst) {
                    continue; // o usuário já pediu outro item
                }
                let lines = lookup(&mut client, &job.text, &job.data).unwrap_or_else(|e| {
                    crate::sys::log(&format!("trade: {e:#}"));
                    let mut m = format!("{e:#}");
                    m.truncate(m.char_indices().nth(90).map_or(m.len(), |(i, _)| i));
                    vec![Line { text: "trade indisponível".into(), style: Style::Warn }, Line { text: m, style: Style::Dim }]
                });
                deliver(job.hwnd, job.generation, lines);
            }
        });
        tx
    });
    let _ = tx.send(job);
}

fn rates_from(d: &Data) -> Option<Rates> {
    let k = d.cache.as_ref().filter(|k| k.exalted_per_divine > 0.0)?;
    Some(Rates {
        exalted_per_divine: k.exalted_per_divine,
        chaos_per_divine: k.chaos_per_divine,
        others: OTHER_CURRENCIES.iter().filter_map(|(id, name)| Some((id.to_string(), k.lookup(name)?.value))).collect(),
    })
}

fn lookup(client: &mut Option<(Lang, TradeClient)>, text: &str, d: &Data) -> Result<Vec<Line>> {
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
    let league = d.cache.as_ref().map(|k| k.league.as_str()).filter(|l| !l.is_empty()).unwrap_or(DEFAULT_LEAGUE);
    let rates = rates_from(d);
    let opts = TradeOpts { rates: rates.clone(), ..TradeOpts::default() };
    let names = if it.lang == Lang::PtBr { d.names.as_deref() } else { None };
    let est = c.price(&it, names, league, &opts)?;
    Ok(format_estimate(&est, rates.as_ref()))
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
            let min = match e.min_divine {
                Some(d) => format!("mín  {}", money(d, rates)),
                None => format!("mín  {} {}", fmt_num(first.amount, ""), first.currency).replace("  ", " "),
            };
            out.push(l(Style::Value, min));
            if let Some(m) = e.median_divine {
                out.push(l(Style::Sub, format!("mediana({}): {}", e.median_n, money(m, rates))));
            }
            out.push(l(Style::Dim, format!("{} anúncios \u{b7} {} mods casados, {} sem par", e.total, e.matched, e.unmatched.len())));
        }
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
        }
    }

    fn rates() -> Rates {
        Rates { exalted_per_divine: 200.0, chaos_per_divine: 100.0, others: HashMap::new() }
    }

    #[test]
    fn with_listings() {
        let e = est(vec![Listing { amount: 2.0, currency: "divine".into(), divine: Some(2.0), indexed: None, seller_online: true }], 40);
        let v = format_estimate(&e, Some(&rates()));
        assert_eq!(v[0].text, "mín  400 ex  \u{b7}  2,00 div");
        assert_eq!(v[1].text, "mediana(3): 600 ex  \u{b7}  3,00 div");
        assert_eq!(v[2].text, "40 anúncios \u{b7} 3 mods casados, 1 sem par");
        assert!(v[3].text.contains("afrouxada"));
    }

    #[test]
    fn empty_and_unknown_currency() {
        let v = format_estimate(&est(vec![], 0), None);
        assert_eq!(v[0].style, Style::Warn);
        let e = est(vec![Listing { amount: 5.0, currency: "weird".into(), divine: None, indexed: None, seller_online: false }], 1);
        let v = format_estimate(&e, None);
        assert_eq!(v[0].text, "mín 5,00 weird");
    }
}

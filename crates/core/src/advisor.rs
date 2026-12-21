//! Conselheiro: vender/guardar itens e lista de compras da build com custo estimado.
//! Subcomando `exc advise`. Dono: agente da frente advisor.
//!
//! # Arquivo de plano da build (JSON)
//! ```json
//! {
//!   "league": "Conquerors of Wraeclast",          // opcional (padrão: liga do cache)
//!   "uniques": ["Crown of Thorns", "Coroa de Espinhos"],   // nomes en ou pt
//!   "bases": [ {"base": "Siege Helmet", "min_ilvl": 75}, "Stalwart Gauntlets" ],
//!   "currency_target_ex": 500                      // opcional: meta de moeda (informativo)
//! }
//! ```
//! `bases` aceita objetos `{base, min_ilvl?}` ou só o nome. Nomes pt são traduzidos pelo `NameMap`.
//!
//! # Fluxo
//! - `split_items`: separa o texto com vários itens colados (cada um começa em `Item Class:` /
//!   `Classe do Item:`).
//! - `evaluate`: preço por item (poe.ninja para moeda/únicos/gemas brutas; trade2 via
//!   [`TradeSource`] para raros/mágicos/normais, limitado por `max_trade`) e veredito.
//! - `shop`: lista de compras do plano com custo e diferença para o saldo.
//!
//! O trade entra por trait ([`TradeSource`]) para os testes não usarem a rede.


use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::economy::PriceCache;
use crate::item::{self, Item, Lang, Rarity};
use crate::names::NameMap;
use crate::trade::{Rates, TradeClient, TradeOpts};

// ---------------------------------------------------------------------------------------
// Plano da build
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct BuildPlan {
    #[serde(default)]
    pub league: Option<String>,
    #[serde(default)]
    pub uniques: Vec<String>,
    #[serde(default)]
    pub bases: Vec<BaseWant>,
    #[serde(default)]
    pub currency_target_ex: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum BaseWant {
    Name(String),
    Full { base: String, #[serde(default)] min_ilvl: Option<u16> },
}

impl BaseWant {
    pub fn name(&self) -> &str {
        match self {
            BaseWant::Name(n) => n,
            BaseWant::Full { base, .. } => base,
        }
    }
    pub fn min_ilvl(&self) -> Option<u16> {
        match self {
            BaseWant::Name(_) => None,
            BaseWant::Full { min_ilvl, .. } => *min_ilvl,
        }
    }
}

impl BuildPlan {
    pub fn from_json(s: &str) -> Result<BuildPlan> {
        serde_json::from_str(s.trim_start_matches('\u{feff}')).context("plano da build inválido (JSON)")
    }

    pub fn load(path: &std::path::Path) -> Result<BuildPlan> {
        let s = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
        Self::from_json(&s)
    }
}

fn tr(names: Option<&NameMap>, s: &str) -> String {
    names.and_then(|m| m.to_en(s)).unwrap_or(s).to_string()
}

fn lc(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Plano com nomes já em inglês e minúsculos, para comparação rápida.
struct Wants {
    uniques: Vec<String>,
    bases: Vec<(String, Option<u16>)>,
}

impl Wants {
    fn new(plan: &BuildPlan, names: Option<&NameMap>) -> Wants {
        Wants {
            uniques: plan.uniques.iter().map(|u| lc(&tr(names, u))).collect(),
            bases: plan.bases.iter().map(|b| (lc(&tr(names, b.name())), b.min_ilvl())).collect(),
        }
    }

    fn wants(&self, it: &Item, names: Option<&NameMap>) -> Option<String> {
        if it.rarity == Rarity::Unique {
            let n = lc(&tr(names, it.name.unwrap_or("")));
            if self.uniques.contains(&n) {
                return Some("único do plano".into());
            }
        }
        if matches!(it.rarity, Rarity::Normal | Rarity::Magic | Rarity::Rare) {
            let base = lc(&tr(names, it.base_type));
            for (b, min) in &self.bases {
                // Mágicos trazem afixos no nome da base: aceita "contém".
                let hit = base == *b || (it.rarity == Rarity::Magic && base.contains(b.as_str()));
                if hit && min.is_none_or(|m| it.item_level.is_none_or(|l| l >= m)) {
                    return Some(format!("base do plano ({b})"));
                }
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------------------
// Separação de itens
// ---------------------------------------------------------------------------------------

fn is_start(line: &str) -> bool {
    let l = line.trim_start_matches('\u{feff}').trim_start();
    l.starts_with("Item Class:") || l.starts_with("Classe do Item:")
}

/// Divide vários itens colados em uma só entrada.
pub fn split_items(text: &str) -> Vec<&str> {
    let mut starts = Vec::new();
    let mut off = 0usize;
    for line in text.split_inclusive('\n') {
        if is_start(line) {
            starts.push(off);
        }
        off += line.len();
    }
    let mut out = Vec::with_capacity(starts.len());
    for (i, &s) in starts.iter().enumerate() {
        let e = starts.get(i + 1).copied().unwrap_or(text.len());
        out.push(text[s..e].trim_end());
    }
    out
}

// ---------------------------------------------------------------------------------------
// Trade (trait, para testes sem rede)
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Quote {
    pub min_div: Option<f64>,
    pub median_div: Option<f64>,
    pub total: u32,
    pub matched: usize,
    pub url: String,
}

pub trait TradeSource {
    fn quote(&mut self, item: &Item, names: Option<&NameMap>) -> Result<Quote>;
}

/// Moedas do trade -> nome no poe.ninja (para converter anúncios em divine).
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

pub fn rates_from_cache(k: &PriceCache) -> Option<Rates> {
    (k.exalted_per_divine > 0.0).then(|| Rates {
        exalted_per_divine: k.exalted_per_divine,
        chaos_per_divine: k.chaos_per_divine,
        others: OTHER_CURRENCIES.iter().filter_map(|(id, n)| Some((id.to_string(), k.lookup(n)?.value))).collect(),
    })
}

/// Trade real: um `TradeClient` por idioma, mantido vivo (stats em memória, limite de taxa).
pub struct LiveTrade {
    pub league: String,
    pub opts: TradeOpts,
    en: Option<TradeClient>,
    pt: Option<TradeClient>,
    /// Armazém do modelo de preço: recebe os anúncios baixados (`PriceStore::sink`).
    pub store: Option<crate::pricemodel::PriceStore>,
}

impl LiveTrade {
    pub fn new(league: &str, rates: Option<Rates>) -> LiveTrade {
        LiveTrade { league: league.into(), opts: TradeOpts { rates, ..TradeOpts::default() }, en: None, pt: None, store: None }
    }
}

impl TradeSource for LiveTrade {
    fn quote(&mut self, it: &Item, names: Option<&NameMap>) -> Result<Quote> {
        let slot = if it.lang == Lang::PtBr { &mut self.pt } else { &mut self.en };
        if slot.is_none() {
            let mut c = TradeClient::new(it.lang)?;
            if let Some(s) = &self.store {
                c.set_listing_sink(Box::new(s.sink()));
            }
            *slot = Some(c);
        }
        let e = slot.as_mut().expect("cliente criado").price(it, names, &self.league, &self.opts)?;
        Ok(Quote { min_div: e.min_divine, median_div: e.median_divine, total: e.total, matched: e.matched, url: e.url })
    }
}

// ---------------------------------------------------------------------------------------
// Vender / guardar
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    #[serde(rename = "VENDER")]
    Vender,
    #[serde(rename = "GUARDAR")]
    Guardar,
    #[serde(rename = "LIXO")]
    Lixo,
    #[serde(rename = "?")]
    Unknown,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Vender => "VENDER",
            Verdict::Guardar => "GUARDAR",
            Verdict::Lixo => "LIXO",
            Verdict::Unknown => "?",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub name: String,
    pub qty: u32,
    pub verdict: Verdict,
    /// Valor total (unidade x quantidade).
    pub divine: Option<f64>,
    pub exalted: Option<f64>,
    /// "ninja" | "trade"
    pub source: Option<&'static str>,
    pub note: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SellReport {
    pub league: String,
    pub lines: Vec<Line>,
    pub sell_div: f64,
    pub sell_ex: f64,
    pub keep_div: f64,
    pub keep_ex: f64,
    pub n_sell: usize,
    pub n_keep: usize,
    pub n_junk: usize,
    pub n_unknown: usize,
    pub trade_queries: usize,
}

pub struct SellOpts {
    pub min_sell_ex: f64,
    /// Máximo de consultas ao trade (0 = não usa o trade).
    pub max_trade: usize,
}

impl Default for SellOpts {
    fn default() -> Self {
        SellOpts { min_sell_ex: 5.0, max_trade: 10 }
    }
}

/// Preço no poe.ninja (valor unitário em divine) com a mesma regra de `exc price`.
pub fn ninja_unit(cache: &PriceCache, names: Option<&NameMap>, it: &Item) -> Option<(String, f64)> {
    let hit = match (it.rarity, it.name) {
        (Rarity::Unique, Some(n)) => {
            let n = tr(names, n);
            cache.lookup_variant(&n, &tr(names, it.base_type)).or_else(|| cache.lookup(&n))
        }
        _ => cache.lookup(&tr(names, it.price_name())).or_else(|| {
            let w = if names.is_some() { "Nível" } else { "Level" };
            it.gem_level.and_then(|lv| cache.lookup(&tr(names, &format!("{} ({w} {lv})", it.price_name()))))
        }),
    }?;
    Some((hit.name.clone(), hit.value))
}

fn display_name(it: &Item) -> String {
    match (it.name, it.base_type) {
        (Some(n), b) if !b.is_empty() && n != b => format!("{n} ({b})"),
        (Some(n), _) => n.to_string(),
        (None, b) => b.to_string(),
    }
}

/// Ordem de prioridade para gastar consultas de trade: raros, únicos, mágicos, normais.
fn trade_rank(r: Rarity) -> Option<u8> {
    match r {
        Rarity::Rare => Some(0),
        Rarity::Unique => Some(1),
        Rarity::Magic => Some(2),
        Rarity::Normal => Some(3),
        _ => None,
    }
}

pub fn evaluate(
    text: &str,
    cache: &PriceCache,
    names: Option<&NameMap>,
    plan: Option<&BuildPlan>,
    mut trade: Option<&mut dyn TradeSource>,
    o: &SellOpts,
) -> SellReport {
    let wants = plan.map(|p| Wants::new(p, names));
    let chunks = split_items(text);
    let items: Vec<std::result::Result<Item, String>> =
        chunks.iter().map(|c| item::parse(c).map_err(|e| e.to_string())).collect();

    // Ordem das consultas de trade (estável dentro de cada prioridade).
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| items[i].as_ref().ok().and_then(|it| trade_rank(it.rarity)).unwrap_or(9));
    let mut budget = if trade.is_some() { o.max_trade } else { 0 };
    let mut rep = SellReport { league: cache.league.clone(), ..Default::default() };
    let mut lines: Vec<Option<Line>> = vec![None; items.len()];

    for i in order {
        let it = match &items[i] {
            Ok(it) => it,
            Err(e) => {
                lines[i] = Some(Line {
                    name: format!("item #{}", i + 1),
                    qty: 1,
                    verdict: Verdict::Unknown,
                    divine: None,
                    exalted: None,
                    source: None,
                    note: format!("não lido: {e}"),
                    url: None,
                });
                continue;
            }
        };
        let qty = it.stack_size.map(|(n, _)| n).unwrap_or(1).max(1);
        let mut line = Line {
            name: display_name(it),
            qty,
            verdict: Verdict::Unknown,
            divine: None,
            exalted: None,
            source: None,
            note: String::new(),
            url: None,
        };
        if let Some((n, unit)) = ninja_unit(cache, names, it) {
            line.divine = Some(unit * qty as f64);
            line.source = Some("ninja");
            line.name = if qty > 1 { format!("{n} x{qty}") } else { n };
        } else if trade_rank(it.rarity).is_some() {
            if let (true, Some(t)) = (budget > 0, trade.as_deref_mut()) {
                budget -= 1;
                rep.trade_queries += 1;
                match t.quote(it, names) {
                    Ok(q) => {
                        line.url = Some(q.url.clone());
                        match q.median_div.or(q.min_div) {
                            Some(v) => {
                                line.divine = Some(v);
                                line.source = Some("trade");
                                line.note = format!("{} anúncios, {} mods casados", q.total, q.matched);
                                if q.matched == 0 && matches!(it.rarity, Rarity::Rare | Rarity::Magic) {
                                    line.note.push_str(" (preço só da base)");
                                }
                            }
                            None => line.note = format!("sem anúncios ({})", q.total),
                        }
                    }
                    Err(e) => line.note = format!("trade falhou: {e}"),
                }
            } else {
                line.note = if trade.is_none() || o.max_trade == 0 { "sem trade".into() } else { "limite de trade".into() };
            }
        } else if it.rarity == Rarity::Gem {
            line.note = "gema lapidada sem preço no ninja".into();
        } else {
            line.note = "não encontrado no cache".into();
        }
        line.exalted = line.divine.map(|d| cache.to_exalted(d));

        let keep = wants.as_ref().and_then(|w| w.wants(it, names));
        line.verdict = if let Some(why) = keep {
            if !line.note.is_empty() {
                line.note.push_str("; ");
            }
            line.note.push_str(&why);
            Verdict::Guardar
        } else {
            match line.exalted {
                Some(ex) if ex >= o.min_sell_ex => Verdict::Vender,
                Some(_) => Verdict::Lixo,
                None => Verdict::Unknown,
            }
        };
        lines[i] = Some(line);
    }

    let mut lines: Vec<Line> = lines.into_iter().flatten().collect();
    lines.sort_by(|a, b| b.divine.unwrap_or(-1.0).total_cmp(&a.divine.unwrap_or(-1.0)));
    for l in &lines {
        match l.verdict {
            Verdict::Vender => {
                rep.n_sell += 1;
                rep.sell_div += l.divine.unwrap_or(0.0);
                rep.sell_ex += l.exalted.unwrap_or(0.0);
            }
            Verdict::Guardar => {
                rep.n_keep += 1;
                rep.keep_div += l.divine.unwrap_or(0.0);
                rep.keep_ex += l.exalted.unwrap_or(0.0);
            }
            Verdict::Lixo => rep.n_junk += 1,
            Verdict::Unknown => rep.n_unknown += 1,
        }
    }
    rep.lines = lines;
    rep
}

// ---------------------------------------------------------------------------------------
// Lista de compras
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ShopLine {
    /// "unique" | "base"
    pub kind: &'static str,
    pub name: String,
    pub divine: Option<f64>,
    pub exalted: Option<f64>,
    pub source: Option<&'static str>,
    pub note: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ShopReport {
    pub league: String,
    pub lines: Vec<ShopLine>,
    pub total_div: f64,
    pub total_ex: f64,
    pub unpriced: usize,
    pub have_ex: Option<f64>,
    /// Quanto falta (ex); 0 se o saldo cobre.
    pub missing_ex: Option<f64>,
    pub currency_target_ex: Option<f64>,
}

/// Item sintético em inglês para a busca de uma base (normal/magic, ilvl mínimo).
pub fn base_query_text(base_en: &str, min_ilvl: Option<u16>) -> String {
    let mut s = format!("Item Class: Unknown\nRarity: Normal\n{base_en}\n--------\n");
    if let Some(l) = min_ilvl {
        s.push_str(&format!("Item Level: {l}\n"));
    }
    s
}

pub fn shop(
    plan: &BuildPlan,
    cache: &PriceCache,
    names: Option<&NameMap>,
    mut trade: Option<&mut dyn TradeSource>,
    have_ex: Option<f64>,
) -> ShopReport {
    let mut rep = ShopReport {
        league: cache.league.clone(),
        have_ex,
        currency_target_ex: plan.currency_target_ex,
        ..Default::default()
    };
    for u in &plan.uniques {
        let en = tr(names, u);
        let mut l = ShopLine { kind: "unique", name: en.clone(), divine: None, exalted: None, source: None, note: String::new(), url: None };
        match cache.lookup(&en) {
            Some(p) => {
                l.divine = Some(p.value);
                l.source = Some("ninja");
                if let Some(n) = p.listings {
                    l.note = format!("{n} anúncios");
                }
            }
            None => l.note = "sem preço no poe.ninja".into(),
        }
        rep.lines.push(l);
    }
    for b in &plan.bases {
        let en = tr(names, b.name());
        let label = match b.min_ilvl() {
            Some(m) => format!("{en} (ilvl {m}+)"),
            None => en.clone(),
        };
        let mut l = ShopLine { kind: "base", name: label, divine: None, exalted: None, source: None, note: String::new(), url: None };
        match trade.as_deref_mut() {
            None => l.note = "sem trade".into(),
            Some(t) => {
                let text = base_query_text(&en, b.min_ilvl());
                match item::parse(&text).map_err(anyhow::Error::from).and_then(|it| t.quote(&it, None)) {
                    Ok(q) => {
                        l.url = Some(q.url);
                        match q.min_div {
                            Some(v) => {
                                l.divine = Some(v);
                                l.source = Some("trade");
                                l.note = format!("mais barata de {} anúncios", q.total);
                            }
                            None => l.note = format!("sem anúncios ({})", q.total),
                        }
                    }
                    Err(e) => l.note = format!("trade falhou: {e}"),
                }
            }
        }
        rep.lines.push(l);
    }
    for l in &mut rep.lines {
        l.exalted = l.divine.map(|d| cache.to_exalted(d));
        match l.divine {
            Some(d) => rep.total_div += d,
            None => rep.unpriced += 1,
        }
    }
    rep.total_ex = cache.to_exalted(rep.total_div);
    rep.missing_ex = have_ex.map(|h| (rep.total_ex - h).max(0.0));
    rep
}


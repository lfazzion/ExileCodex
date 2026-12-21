//! Subcomando `exc trade`: preço de raros, mágicos e bases no trade2 oficial.
//!
//! - `exc trade price [arquivo]`: busca os anúncios mais baratos e resume em uma linha.
//! - `exc trade url [arquivo]`: só a URL da busca (sem rede para o trade; usa o cache de stats).

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result};
use exc_core::economy::{PriceCache, default_cache_path, now_secs};
use exc_core::item::{self, Item, Lang};
use exc_core::names::{NameMap, default_names_path};
use exc_core::trade::{Plan, Rates, StatDb, TradeClient, TradeEstimate, TradeOpts, url_for};

const NAMES_MAX_AGE_SECS: u64 = 7 * 24 * 3600;
const DEFAULT_LEAGUE: &str = "Conquerors of Wraeclast";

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

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    cmd: Sub,
}

#[derive(clap::Subcommand)]
enum Sub {
    /// Preço estimado: anúncios mais baratos com os mods do item
    Price(Common),
    /// Só a URL da busca no site (abre no navegador)
    Url(Common),
}

#[derive(clap::Args)]
struct Common {
    /// Arquivo com o texto do item (padrão: stdin)
    file: Option<PathBuf>,
    /// Liga (padrão: a do cache de preços; senão a liga atual conhecida)
    #[arg(long)]
    league: Option<String>,
    /// securable (compra instantânea) | available (instantânea + em pessoa) | online (em pessoa) | any
    #[arg(long, default_value = "securable")]
    status: String,
    /// Não afrouxar a busca quando houver poucos anúncios
    #[arg(long)]
    exact: bool,
}

pub fn run(a: Args, json: bool) -> Result<()> {
    match a.cmd {
        Sub::Price(c) => price(c, json),
        Sub::Url(c) => url(c, json),
    }
}

fn read_text(file: &Option<PathBuf>) -> Result<String> {
    match file {
        Some(f) => std::fs::read_to_string(f).with_context(|| format!("lendo {}", f.display())),
        None => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            Ok(s)
        }
    }
}

/// Cópia pequena do helper de main.rs: carrega ou baixa o mapa de nomes pt -> en.
fn load_names(lang: &str) -> Result<NameMap> {
    let path = default_names_path(lang);
    if let Ok(m) = NameMap::load(&path) {
        if now_secs().saturating_sub(m.fetched_at) < NAMES_MAX_AGE_SECS {
            return Ok(m);
        }
    }
    let m = NameMap::build(lang)?;
    m.save(&path)?;
    Ok(m)
}

struct Ctx {
    league: String,
    rates: Option<Rates>,
    opts: TradeOpts,
}

fn ctx(c: &Common) -> Ctx {
    let cache = PriceCache::load(&default_cache_path()).ok();
    let league = c
        .league
        .clone()
        .or_else(|| cache.as_ref().map(|k| k.league.clone()).filter(|l| !l.is_empty()))
        .unwrap_or_else(|| DEFAULT_LEAGUE.to_string());
    let rates = cache.as_ref().filter(|k| k.exalted_per_divine > 0.0).map(|k| Rates {
        exalted_per_divine: k.exalted_per_divine,
        chaos_per_divine: k.chaos_per_divine,
        others: OTHER_CURRENCIES
            .iter()
            .filter_map(|(id, name)| Some((id.to_string(), k.lookup(name)?.value)))
            .collect(),
    });
    let opts = TradeOpts { rates: rates.clone(), status: c.status.clone(), relax: !c.exact, ..TradeOpts::default() };
    Ctx { league, rates, opts }
}

fn names_for(it: &Item) -> Result<Option<NameMap>> {
    Ok(match it.lang {
        Lang::PtBr => Some(load_names("pt")?),
        Lang::En => None,
    })
}

fn price(c: Common, json: bool) -> Result<()> {
    let text = read_text(&c.file)?;
    let it = item::parse(&text)?;
    let cx = ctx(&c);
    let names = names_for(&it)?;
    let mut client = TradeClient::new(it.lang)?;
    crate::cmd_model::attach_sink(&mut client, &cx.league, cx.rates.clone());
    let est = client.price(&it, names.as_ref(), &cx.league, &cx.opts)?;
    if json {
        println!("{}", serde_json::to_string(&est)?);
    } else {
        print_est(&it, &est, cx.rates.as_ref());
    }
    Ok(())
}

fn url(c: Common, json: bool) -> Result<()> {
    let text = read_text(&c.file)?;
    let it = item::parse(&text)?;
    let cx = ctx(&c);
    let names = names_for(&it)?;
    let stats = StatDb::load_or_fetch(if it.lang == Lang::PtBr { "pt" } else { "en" })?;
    let (url, plan): (String, Plan) = url_for(&it, names.as_ref(), &stats, &cx.league, &cx.opts)?;
    if json {
        println!(
            "{}",
            serde_json::json!({"url": url, "matched": plan.matched.len(), "unmatched": plan.unmatched, "warnings": plan.warnings})
        );
    } else {
        println!("{url}");
    }
    Ok(())
}

fn fmt_num(x: f64) -> String {
    if x.fract().abs() < 1e-9 { format!("{x:.0}") } else { format!("{x:.2}") }
}

fn fmt_div(d: f64, rates: Option<&Rates>) -> String {
    let ex = rates.map(|r| format!(" = {:.1} ex", d * r.exalted_per_divine)).unwrap_or_default();
    if d >= 1.0 { format!("{d:.2} div{ex}") } else { format!("{d:.3} div{ex}") }
}

fn print_est(it: &Item, e: &TradeEstimate, rates: Option<&Rates>) {
    let label = it.name.unwrap_or(it.base_type);
    if e.listings.is_empty() {
        println!("{label}: sem anúncios ({} no total) | {} mods casados, {} sem par | {}", e.total, e.matched, e.unmatched.len(), e.url);
    } else {
        let first = &e.listings[0];
        let (amount, currency) = (e.min_amount.unwrap_or(first.amount), e.min_currency.clone().unwrap_or_else(|| first.currency.clone()));
        let mut s = format!("{label}: mín {} {}", fmt_num(amount), currency);
        if let (Some(d), true) = (e.min_divine, currency != "divine") {
            s.push_str(&format!(" ({})", fmt_div(d, rates)));
        }
        if let Some(m) = e.median_divine {
            s.push_str(&format!(" | mediana({}) {}", e.median_n, fmt_div(m, rates)));
        }
        s.push_str(&format!(
            " | {} anúncios ({} lidos) | {} mods casados, {} sem par",
            e.total,
            e.listings.len(),
            e.matched,
            e.unmatched.len()
        ));
        if e.relaxed > 0 {
            s.push_str(&format!(" | busca afrouxada (nível {})", e.relaxed));
        }
        if e.baits > 0 {
            s.push_str(&format!(" | iscas ignoradas: {}", e.baits));
        }
        if e.outliers > 0 {
            s.push_str(" | valor extremo descartado: 1");
        }
        s.push_str(&format!(" | {}", e.url));
        println!("{s}");
    }
    if !e.unmatched.is_empty() {
        println!("sem par: {}", e.unmatched.join("; "));
    }
    for w in &e.warnings {
        println!("aviso: {w}");
    }
}

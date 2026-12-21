//! Subcomando `exc advise`: o que vender/guardar e lista de compras da build.
//!
//! - `exc advise sell [arquivo] [--plan plano.json] [--no-trade] [--max-trade N] [--min-sell-ex X]`
//! - `exc advise shop plano.json [--have-ex N] [--no-trade]`
//!
//! Formato do plano: veja `exc_core::advisor`.

use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Context, Result};
use exc_core::advisor::{self, BuildPlan, LiveTrade, SellOpts, SellReport, ShopReport, TradeSource, Verdict};
use exc_core::economy::{PriceCache, default_cache_path, now_secs};
use exc_core::names::{NameMap, default_names_path};

const NAMES_MAX_AGE_SECS: u64 = 7 * 24 * 3600;
const DEFAULT_LEAGUE: &str = "Conquerors of Wraeclast";

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    cmd: Sub,
    /// Liga (padrão: a do plano, senão a do cache de preços)
    #[arg(long, global = true)]
    league: Option<String>,
    /// Não consulta o trade (só poe.ninja)
    #[arg(long, global = true)]
    no_trade: bool,
}

#[derive(clap::Subcommand)]
enum Sub {
    /// Vários itens copiados (arquivo ou stdin): VENDER / GUARDAR / LIXO / ?
    Sell {
        /// Arquivo com os textos dos itens concatenados (padrão: stdin se houver pipe; senão o histórico do overlay)
        file: Option<PathBuf>,
        /// Plano da build: itens desejados viram GUARDAR
        #[arg(long)]
        plan: Option<PathBuf>,
        /// Valor mínimo (em exalted) para valer vender
        #[arg(long, default_value_t = 5.0)]
        min_sell_ex: f64,
        /// Máximo de consultas ao trade (raros, mágicos, normais)
        #[arg(long, default_value_t = 10)]
        max_trade: usize,
    },
    /// Lista de compras do plano, com custo e o que falta
    Shop {
        plan: PathBuf,
        /// Saldo atual em exalted
        #[arg(long)]
        have_ex: Option<f64>,
    },
}

fn load_names() -> Result<NameMap> {
    let path = default_names_path("pt");
    if let Ok(m) = NameMap::load(&path) {
        if now_secs().saturating_sub(m.fetched_at) < NAMES_MAX_AGE_SECS {
            return Ok(m);
        }
    }
    let m = NameMap::build("pt")?;
    m.save(&path)?;
    Ok(m)
}

/// Textos dos itens consultados pelo overlay (`%LOCALAPPDATA%\ExileCodex\history.json`), separados por linha em branco.
fn history_texts() -> Result<String> {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    let p = base.join("ExileCodex").join("history.json");
    let b = std::fs::read(&p).with_context(|| format!("sem arquivo e sem pipe: o histórico do overlay ({}) não existe", p.display()))?;
    let v: serde_json::Value = serde_json::from_slice(&b).context("history.json inválido")?;
    let mut out = String::new();
    for e in v.get("entries").and_then(|e| e.as_array()).into_iter().flatten() {
        if let Some(t) = e.get("text").and_then(|t| t.as_str()) {
            out.push_str(t.trim_end());
            out.push_str("\n\n");
        }
    }
    anyhow::ensure!(!out.is_empty(), "o histórico do overlay está vazio");
    Ok(out)
}

fn fmt_div(d: f64) -> String {
    if d >= 1.0 { format!("{d:.2} div") } else { format!("{d:.3} div") }
}

pub fn run(a: Args, json: bool) -> Result<()> {
    let cache = PriceCache::load(&default_cache_path()).context("cache de preços ausente: rode `exc sync`")?;
    // Cliente pt-BR: o mapa serve tanto para itens quanto para nomes do plano.
    let names = load_names().ok();
    let names = names.as_ref();
    match a.cmd {
        Sub::Sell { file, plan, min_sell_ex, max_trade } => {
            let text = match &file {
                Some(f) => std::fs::read_to_string(f).with_context(|| format!("lendo {}", f.display()))?,
                None if std::io::stdin().is_terminal() => history_texts()?,
                None => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s)?;
                    s
                }
            };
            let plan = plan.map(|p| BuildPlan::load(&p)).transpose()?;
            let league = a
                .league
                .or_else(|| plan.as_ref().and_then(|p| p.league.clone()))
                .or_else(|| Some(cache.league.clone()).filter(|l| !l.is_empty()))
                .unwrap_or_else(|| DEFAULT_LEAGUE.into());
            let mut live = LiveTrade::new(&league, advisor::rates_from_cache(&cache));
            if !a.no_trade {
                live.store = crate::cmd_model::open_store(&league, advisor::rates_from_cache(&cache));
            }
            let t: Option<&mut dyn TradeSource> = if a.no_trade { None } else { Some(&mut live) };
            let rep = advisor::evaluate(&text, &cache, names, plan.as_ref(), t, &SellOpts { min_sell_ex, max_trade });
            if json {
                println!("{}", serde_json::to_string(&rep)?);
            } else {
                print_sell(&rep);
            }
        }
        Sub::Shop { plan, have_ex } => {
            let plan = BuildPlan::load(&plan)?;
            let league = a
                .league
                .or_else(|| plan.league.clone())
                .or_else(|| Some(cache.league.clone()).filter(|l| !l.is_empty()))
                .unwrap_or_else(|| DEFAULT_LEAGUE.into());
            let mut live = LiveTrade::new(&league, advisor::rates_from_cache(&cache));
            if !a.no_trade {
                live.store = crate::cmd_model::open_store(&league, advisor::rates_from_cache(&cache));
            }
            let t: Option<&mut dyn TradeSource> = if a.no_trade { None } else { Some(&mut live) };
            let rep = advisor::shop(&plan, &cache, names, t, have_ex);
            if json {
                println!("{}", serde_json::to_string(&rep)?);
            } else {
                print_shop(&rep);
            }
        }
    }
    Ok(())
}

fn print_sell(r: &SellReport) {
    for l in &r.lines {
        let v = match (l.divine, l.exalted) {
            (Some(d), Some(e)) => format!("{e:.1} ex ({})", fmt_div(d)),
            _ => "-".into(),
        };
        let src = l.source.map(|s| format!(" [{s}]")).unwrap_or_default();
        let note = if l.note.is_empty() { String::new() } else { format!(" | {}", l.note) };
        println!("{:<7} {} | {}{src}{note}", l.verdict.label(), v, l.name);
    }
    println!(
        "vender: {} itens = {:.1} ex ({}) | guardar: {} ({:.1} ex) | lixo: {} | ?: {} | trade: {} consultas",
        r.n_sell, r.sell_ex, fmt_div(r.sell_div), r.n_keep, r.keep_ex, r.n_junk, r.n_unknown, r.trade_queries
    );
    if r.lines.iter().any(|l| l.verdict == Verdict::Lixo) {
        println!("LIXO: abaixo do mínimo; venda ao vendedor/desencante.");
    }
}

fn print_shop(r: &ShopReport) {
    for l in &r.lines {
        let v = match (l.divine, l.exalted) {
            (Some(d), Some(e)) => format!("{e:.1} ex ({})", fmt_div(d)),
            _ => "sem preço".into(),
        };
        let url = l.url.as_deref().map(|u| format!(" | {u}")).unwrap_or_default();
        let note = if l.note.is_empty() { String::new() } else { format!(" | {}", l.note) };
        println!("{:<6} {} | {v}{note}{url}", l.kind, l.name);
    }
    println!("total: {:.1} ex ({}){}", r.total_ex, fmt_div(r.total_div), if r.unpriced > 0 { format!(" + {} sem preço", r.unpriced) } else { String::new() });
    if let (Some(h), Some(m)) = (r.have_ex, r.missing_ex) {
        if m > 0.0 {
            println!("tem {h:.1} ex: faltam {m:.1} ex");
        } else {
            println!("tem {h:.1} ex: saldo cobre a lista");
        }
    }
    if let Some(t) = r.currency_target_ex {
        println!("meta de moeda do plano: {t:.0} ex");
    }
    println!("nota: o filtro de itens não age em vendedores; compras em lojas/NPCs são manuais, use esta lista.");
}

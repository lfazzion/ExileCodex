//! Subcomando `exc model`: modelo local de preço (anúncios guardados, limiares de confiança e coleta).
//!
//! - `exc model status [--recompute]`: registros por classe, limiares do backtest, orçamento da
//!   coleta e os 10 alvos de coleta mais prioritários, com a decomposição da pontuação.
//! - `exc model seed --buscas N [--classe X] [--plano plano.json]`: coleta N buscas (10 anúncios
//!   cada) dentro do orçamento (2/min, 150 por 6 h) e sem passar de 50% do limite do servidor.
//!
//! Também reúne os ajudantes de `exc price`/`exc trade`/`exc advise` para ligar o armazém ao
//! cliente do trade e para responder pelo modelo.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use exc_core::advisor;
use exc_core::economy::{PriceCache, default_cache_path};
use exc_core::item::Lang;
use exc_core::pricemodel::seed::{self, Env, SeedState, Step};
use exc_core::pricemodel::{Assessment, Gate, PriceStore};
use exc_core::trade::{self, Rates, TradeClient};
use serde_json::json;

const DEFAULT_LEAGUE: &str = "Conquerors of Wraeclast";

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    cmd: Sub,
}

#[derive(clap::Subcommand)]
enum Sub {
    /// Registros, limiares de confiança, orçamento da coleta e alvos prioritários
    Status {
        /// Refaz o backtest (senão só quando passou de +500 anúncios)
        #[arg(long)]
        recompute: bool,
    },
    /// Coleta anúncios do trade para o modelo (respeita o orçamento e o limite do servidor)
    Seed {
        /// Quantas buscas fazer (10 anúncios cada)
        #[arg(long, default_value_t = 6)]
        buscas: u32,
        /// Só esta classe (ex.: accessory.ring, anéis, rings)
        #[arg(long)]
        classe: Option<String>,
        /// Plano da build (padrão: %LOCALAPPDATA%\ExileCodex\plan.json, se existir)
        #[arg(long)]
        plano: Option<PathBuf>,
    },
}

pub fn run(a: Args, json: bool) -> Result<()> {
    match a.cmd {
        Sub::Status { recompute } => status(recompute, json),
        Sub::Seed { buscas, classe, plano } => seed_cmd(buscas, classe, plano, json),
    }
}

/// Liga e taxas do cache de preços (liga padrão se não houver cache).
pub fn league_and_rates() -> (String, Option<Rates>) {
    match PriceCache::load(&default_cache_path()) {
        Ok(c) => {
            let league = if c.league.is_empty() { DEFAULT_LEAGUE.to_string() } else { c.league.clone() };
            (league, advisor::rates_from_cache(&c))
        }
        Err(_) => (DEFAULT_LEAGUE.to_string(), None),
    }
}

/// Armazém da liga (cria vazio se não existir). `None` só se o arquivo não puder ser aberto.
pub fn open_store(league: &str, rates: Option<Rates>) -> Option<PriceStore> {
    PriceStore::open(league, rates.unwrap_or_default()).ok()
}

/// Liga o armazém ao cliente: todos os anúncios baixados passam a ser guardados.
pub fn attach_sink(client: &mut TradeClient, league: &str, rates: Option<Rates>) -> Option<PriceStore> {
    let store = open_store(league, rates)?;
    client.set_listing_sink(Box::new(store.sink()));
    Some(store)
}

fn money(div: f64, rates: Option<&Rates>) -> String {
    match rates {
        Some(r) => format!("{:.1} ex", div * r.exalted_per_divine),
        None => format!("{div:.3} div"),
    }
}

/// "modelo: ~X ex (faixa A–B, N parecidos)".
pub fn model_line(a: &Assessment, rates: Option<&Rates>) -> String {
    format!(
        "modelo: ~{} (faixa {}\u{2013}{}, {} parecidos, confiança {:.2}{})",
        money(a.pred.divine, rates),
        money(a.pred.low, rates).trim_end_matches(" ex"),
        money(a.pred.high, rates),
        a.pred.neighbors,
        a.pred.confidence,
        if a.trusted { "" } else { ", abaixo do limiar da classe" }
    )
}

pub fn model_json(a: &Assessment, rates: Option<&Rates>) -> serde_json::Value {
    let ex = |d: f64| rates.map(|r| d * r.exalted_per_divine);
    json!({"source": "model", "class": a.class, "trusted": a.trusted, "divine": a.pred.divine, "exalted": ex(a.pred.divine),
        "low_divine": a.pred.low, "high_divine": a.pred.high, "neighbors": a.pred.neighbors,
        "confidence": a.pred.confidence, "basis": a.pred.basis})
}

fn fmt_ts(secs: u64) -> String {
    if secs == 0 { "nunca".into() } else { format!("há {} min", trade::now_secs().saturating_sub(secs) / 60) }
}

fn status(recompute: bool, json: bool) -> Result<()> {
    let (league, rates) = league_and_rates();
    let store = PriceStore::open(&league, rates.clone().unwrap_or_default())?;
    let mut gate = Gate::load(&league);
    if recompute || gate.stale(store.len()) {
        gate = exc_core::pricemodel::recompute(&store, trade::now_secs());
    }
    let st = SeedState::load();
    let now = trade::now_secs();
    // Alvos: precisa dos stats do trade (baixa se faltar).
    let env = Env::new(store.clone(), &league, None)?;
    let ranked = env.ranked(&st, now);
    if json {
        let targets: Vec<_> = ranked
            .iter()
            .take(10)
            .map(|t| json!({"target": t.label(), "score": t.score, "effective": t.effective, "demand": t.parts.demand, "plan": t.parts.plan,
                "need": t.parts.need, "value": t.parts.value, "curated": t.parts.curated, "tmpl": t.parts.tmpl, "fallback": t.parts.fallback}))
            .collect();
        println!(
            "{}",
            json!({"league": league, "records": store.len(), "gate": gate, "budget": {"last_min": st.used_in(60, now), "last_6h": st.used_in(21_600, now),
                "searches": st.searches, "collected": st.collected}, "targets": targets})
        );
        return Ok(());
    }
    println!("{league}: {} anúncios; backtest {} (com {} anúncios)", store.len(), fmt_ts(gate.built_at), gate.at_records);
    println!("{:<18} {:>7} {:>7} {:>9} {:>14} {:>8}", "classe", "reg.", "limiar", "<2x@lim.", "cobertura", "<2x tudo");
    for (class, n) in store.class_counts() {
        match gate.classes.get(&class) {
            Some(c) => {
                let thr = c.min_conf.map_or("-".to_string(), |t| format!("{t:.1}"));
                let at = c.min_conf.map_or("-".to_string(), |_| format!("{:.0}% n{}", 100.0 * c.at_within_2x, c.at_n));
                let cov = if c.evaluated > 0 { 100.0 * c.predicted as f32 / c.evaluated as f32 } else { 0.0 };
                println!("{class:<18} {n:>7} {thr:>7} {at:>9} {:>14} {:>7.0}%", format!("{cov:.0}% de {}", c.evaluated), 100.0 * c.within_2x);
            }
            None => println!("{class:<18} {n:>7} {:>7} (sem backtest ainda)", "-"),
        }
    }
    if store.is_empty() {
        println!("(armazém vazio: use o overlay/`exc price` ou `exc model seed`)");
    }
    println!("sem limiar = o modelo nunca responde no lugar do trade para essa classe");
    println!(
        "coleta: {}/{} buscas no último minuto, {}/{} nas últimas 6 h; {} buscas e {} anúncios no total",
        st.used_in(60, now),
        seed::MAX_PER_MIN,
        st.used_in(21_600, now),
        seed::MAX_PER_6H,
        st.searches,
        st.collected
    );
    let fb = ranked.first().is_some_and(|t| t.parts.fallback);
    println!("alvos de coleta (top 10{}):", if fb { ", rotação fixa: ainda sem histórico, plano nem demand.json" } else { "" });
    for (i, t) in ranked.iter().take(10).enumerate() {
        let p = &t.parts;
        println!(
            "{:>2}. {}\n    pontuação {:.3} (efetiva {:.3}) = demanda {:.2}, plano {:.2}, carência {:.2}, valor {:.2}, curado {:.2}; filtro x{:.2}",
            i + 1,
            t.label(),
            t.score,
            t.effective,
            p.demand,
            p.plan,
            p.need,
            p.value,
            p.curated,
            p.tmpl
        );
    }
    Ok(())
}

fn class_arg(s: &str) -> Result<String> {
    if s.contains('.') {
        return Ok(s.to_lowercase());
    }
    match trade::category_for(s) {
        Some(c) => Ok(c.to_string()),
        None => bail!("classe desconhecida: {s} (use algo como accessory.ring, rings ou anéis)"),
    }
}

fn seed_cmd(buscas: u32, classe: Option<String>, plano: Option<PathBuf>, json: bool) -> Result<()> {
    let (league, rates) = league_and_rates();
    let store = PriceStore::open(&league, rates.clone().unwrap_or_default())?;
    let mut client = TradeClient::new(Lang::En)?;
    client.set_listing_sink(Box::new(store.sink()));
    let mut env = Env::new(store.clone(), &league, plano)?;
    env.only_class = classe.as_deref().map(class_arg).transpose()?;
    let start_len = store.len();
    let mut done = 0u32;
    let mut results = Vec::new();
    while done < buscas {
        let now = trade::now_secs();
        match seed::run_step(&mut client, &env, now) {
            Ok(Step::Done { target, band, fetched, added, total }) => {
                done += 1;
                if json {
                    results.push(json!({"target": target, "band": band, "fetched": fetched, "added": added, "total": total}));
                } else {
                    println!("[{done}/{buscas}] {target} ({band}): {fetched} baixados, {added} novos, {total} no servidor");
                }
            }
            Ok(Step::Wait { secs, why }) => {
                if secs > 90 {
                    println!("parando: {why}, aguarde ~{secs} s");
                    break;
                }
                if !json {
                    println!("aguardando {secs} s ({why})");
                }
                std::thread::sleep(Duration::from_secs(secs + 1));
            }
            Ok(Step::Idle) => {
                println!("sem alvos para coletar");
                break;
            }
            Err(e) => {
                println!("parando: {e:#}");
                break;
            }
        }
    }
    let gate = exc_core::pricemodel::recompute(&store, trade::now_secs());
    let trusted: Vec<&String> = gate.classes.iter().filter(|(_, c)| c.min_conf.is_some()).map(|(k, _)| k).collect();
    if json {
        println!("{}", json!({"searches": done, "added": store.len() - start_len.min(store.len()), "records": store.len(), "trusted_classes": trusted, "steps": results}));
    } else {
        println!(
            "{done} buscas; armazém: {} anúncios (+{}); classes com limiar de confiança: {}",
            store.len(),
            store.len().saturating_sub(start_len),
            if trusted.is_empty() { "nenhuma ainda".to_string() } else { trusted.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ") }
        );
    }
    Ok(())
}

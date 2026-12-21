use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use exc_core::economy::{PriceCache, default_cache_path};
use exc_core::item::{self, Lang, Rarity};
use exc_core::names::{NameMap, default_names_path};
use exc_core::trade::{self, Rates, TradeOpts};

/// Tradução de nomes muda só com patch do jogo: revalida a cada 7 dias.
const NAMES_MAX_AGE_SECS: u64 = 7 * 24 * 3600;

/// Carrega o mapa de nomes do idioma; baixa se ausente ou velho.
fn load_or_build_names(lang: &str) -> Result<NameMap> {
    let path = default_names_path(lang);
    if let Ok(m) = NameMap::load(&path) {
        if exc_core::economy::now_secs().saturating_sub(m.fetched_at) < NAMES_MAX_AGE_SECS {
            return Ok(m);
        }
    }
    let m = NameMap::build(lang)?;
    m.save(&path)?;
    Ok(m)
}

/// Cache é considerado velho depois disto (o poe.ninja atualiza ~1x/hora no PoE2).
const MAX_AGE_SECS: u64 = 3600;

/// ExileCodex: builds, preços e filtros para Path of Exile 2.
/// Saída curta por padrão; use --json para saída estruturada.
#[derive(Parser)]
#[command(name = "exc", version)]
struct Cli {
    /// Saída em JSON compacto
    #[arg(long, global = true)]
    json: bool,
    /// Caminho do cache de preços (padrão: %LOCALAPPDATA%\ExileCodex\cache\prices.json)
    #[arg(long, global = true)]
    cache: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Atualiza o cache de preços do poe.ninja
    Sync {
        /// Liga (padrão: a liga temporária atual)
        #[arg(long)]
        league: Option<String>,
    },
    /// Preço de um item: texto copiado com Ctrl+C, via arquivo ou stdin
    Price {
        /// Arquivo com o texto do item (padrão: stdin)
        file: Option<PathBuf>,
        /// Não consultar o trade2 para raros/mágicos/bases
        #[arg(long)]
        no_trade: bool,
        /// Responder só pelo modelo local de preço (sem trade), mesmo com confiança baixa
        #[arg(long)]
        modelo_only: bool,
        /// Não usar o modelo local: sempre consultar o trade
        #[arg(long)]
        sem_modelo: bool,
        /// securable (compra instantânea) | available | online (em pessoa) | any
        #[arg(long, default_value = "securable")]
        status: String,
    },
    /// Calcula e compara builds com o Path of Building
    Build(cmd_build::Args),
    /// Gera o filtro de itens para a build e a liga atual
    Filter(cmd_filter::Args),
    /// Busca e preço no site de trade (raros, bases, buscas da build)
    Trade(cmd_trade::Args),
    /// Conselheiro: o que vender/guardar e lista de compras da build
    Advise(cmd_advise::Args),
    /// Modelo local de preço: situação, limiares e coleta de dados
    Model(cmd_model::Args),
    /// Minera sinergias nos dados do jogo (ex.: velocidade de ataque -> deslocamento)
    Sinergias(cmd_synergy::Args),
}

mod cmd_advise;
mod cmd_build;
mod cmd_filter;
mod cmd_model;
mod cmd_synergy;
mod cmd_trade;

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cache_path = cli.cache.clone().unwrap_or_else(default_cache_path);
    match cli.cmd {
        Cmd::Sync { league } => sync(&cache_path, league.as_deref(), cli.json),
        Cmd::Price { file, no_trade, modelo_only, sem_modelo, status } => {
            price(&cache_path, file, PriceFlags { no_trade, modelo_only, sem_modelo, status }, cli.json)
        }
        Cmd::Build(a) => cmd_build::run(a, cli.json),
        Cmd::Filter(a) => cmd_filter::run(a, cli.json),
        Cmd::Trade(a) => cmd_trade::run(a, cli.json),
        Cmd::Advise(a) => cmd_advise::run(a, cli.json),
        Cmd::Model(a) => cmd_model::run(a, cli.json),
        Cmd::Sinergias(a) => cmd_synergy::run(a, cli.json),
    }
}

fn sync(path: &PathBuf, league: Option<&str>, json: bool) -> Result<()> {
    let (cache, rep) = PriceCache::sync(league)?;
    cache.save(path)?;
    // Cliente do usuário é pt-BR; mantém a tradução de nomes em dia junto.
    let names = load_or_build_names("pt")?;
    if json {
        let failed: Vec<_> = rep.failed.iter().map(|(t, e)| serde_json::json!({"type": t, "error": e})).collect();
        println!(
            "{}",
            serde_json::json!({"league": rep.league, "entries": rep.entries, "names_pt": names.len(), "ms": rep.elapsed_ms as u64, "failed": failed})
        );
    } else {
        println!("{}: {} preços em {} ms; {} nomes pt", rep.league, rep.entries, rep.elapsed_ms, names.len());
        for (t, e) in &rep.failed {
            println!("falhou {t}: {e}");
        }
    }
    Ok(())
}

struct PriceFlags {
    no_trade: bool,
    modelo_only: bool,
    sem_modelo: bool,
    status: String,
}

fn price(path: &PathBuf, file: Option<PathBuf>, fl: PriceFlags, json: bool) -> Result<()> {
    let no_trade = fl.no_trade;
    let text = match file {
        Some(f) => std::fs::read_to_string(&f).with_context(|| format!("lendo {}", f.display()))?,
        None => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        }
    };
    let it = item::parse(&text)?;
    let cache = PriceCache::load(path).context("cache de preços ausente: rode `exc sync`")?;
    let stale = cache.is_stale(MAX_AGE_SECS);

    // Cliente em pt-BR: traduz nomes para o inglês do poe.ninja.
    let names = match it.lang {
        Lang::PtBr => Some(load_or_build_names("pt")?),
        Lang::En => None,
    };
    let tr = |s: &str| -> String {
        names.as_ref().and_then(|m| m.to_en(s)).unwrap_or(s).to_string()
    };
    // Nome da gema bruta com nível, no idioma do cliente.
    let lvl_word = if names.is_some() { "Nível" } else { "Level" };

    let name = tr(it.price_name());
    let hit = match (it.rarity, it.name) {
        (Rarity::Unique, Some(n)) => {
            let n = tr(n);
            cache.lookup_variant(&n, &tr(it.base_type)).or_else(|| cache.lookup(&n))
        }
        _ => cache.lookup(&name).or_else(|| {
            // poe.ninja nomeia gemas brutas com o nível: "Uncut Skill Gem (Level 14)".
            it.gem_level.and_then(|lv| {
                cache.lookup(&tr(&format!("{} ({lvl_word} {lv})", it.price_name())))
            })
        }),
    };
    let qty = it.stack_size.map(|(n, _)| n).unwrap_or(1) as f64;

    match hit {
        Some(p) => {
            let div = p.value * qty;
            let ex = cache.to_exalted(div);
            if json {
                println!(
                    "{}",
                    serde_json::json!({"name": p.name, "qty": qty, "divine": div, "exalted": ex,
                        "unit_divine": p.value, "category": p.category, "listings": p.listings,
                        "league": cache.league, "stale": stale})
                );
            } else {
                let q = if qty > 1.0 { format!(" x{qty}") } else { String::new() };
                println!("{}{q}: {} | {ex:.1} ex ({})", p.name, fmt_div(div), p.category);
                if stale {
                    println!("aviso: cache com mais de 1 h; rode `exc sync`");
                }
            }
        }
        None if !no_trade && matches!(it.rarity, Rarity::Rare | Rarity::Magic | Rarity::Normal) => {
            // Raros, mágicos e bases: estimativa pelo trade2.
            let opts = TradeOpts {
                rates: Some(Rates {
                    exalted_per_divine: cache.exalted_per_divine,
                    chaos_per_divine: cache.chaos_per_divine,
                    others: Default::default(),
                }),
                ..TradeOpts::default()
            };
            let opts = TradeOpts { status: fl.status.clone(), ..opts };
            let rates = opts.rates.clone();
            let mut client = trade::TradeClient::new(it.lang)?;
            let store = cmd_model::attach_sink(&mut client, &cache.league, rates.clone());
            // Modelo local: responde sem trade só se a confiança passa do limiar da classe (ou com --modelo-only).
            let mut guess = None;
            if let (Some(store), false, true) = (&store, fl.sem_modelo, matches!(it.rarity, Rarity::Rare | Rarity::Magic)) {
                let gate = exc_core::pricemodel::Gate::load(&cache.league);
                guess = exc_core::pricemodel::assess(store, &gate, &it, names.as_ref(), &client.stats, &fl.status);
                if let Some(a) = guess.as_ref().filter(|a| a.trusted || fl.modelo_only) {
                    if json {
                        println!("{}", cmd_model::model_json(a, rates.as_ref()));
                    } else {
                        println!("{name}: {}", cmd_model::model_line(a, rates.as_ref()));
                    }
                    return Ok(());
                }
            }
            if fl.modelo_only {
                println!("{name}: modelo sem previsão para este item (poucos anúncios parecidos); rode sem --modelo-only");
                return Ok(());
            }
            let est = client.price(&it, names.as_ref(), &cache.league, &opts)?;
            if json {
                println!("{}", serde_json::to_string(&est)?);
            } else {
                let med = est.median_divine.map(|d| format!("{:.1} ex", cache.to_exalted(d))).unwrap_or("?".into());
                let min = match (est.min_amount, &est.min_currency) {
                    (Some(a), Some(c)) => format!("{a} {c}"),
                    _ => "?".into(),
                };
                if let Some(g) = guess.as_ref() {
                    println!("{}", cmd_model::model_line(g, opts.rates.as_ref()));
                }
                println!(
                    "{name}: mín {min} | mediana {med} | {} anúncios | {}/{} mods{}{}{}",
                    est.total,
                    est.matched,
                    est.matched + est.unmatched.len(),
                    if est.relaxed > 0 { " | busca relaxada" } else { "" },
                    if est.baits > 0 { format!(" | iscas ignoradas: {}", est.baits) } else { String::new() },
                    if est.outliers > 0 { " | valor extremo descartado: 1" } else { "" }
                );
                println!("{}", est.url);
            }
        }
        None => {
            let why = match it.rarity {
                Rarity::Rare | Rarity::Magic | Rarity::Normal => "sem preço no poe.ninja (raro/mágico/base: precisa do trade2)",
                Rarity::Gem => "gemas lapidadas não têm preço no poe.ninja (só as brutas)",
                _ => "não encontrado no cache",
            };
            if json {
                println!("{}", serde_json::json!({"name": name, "found": false, "reason": why}));
            } else {
                println!("{name}: {why}");
            }
        }
    }
    Ok(())
}

/// Valor em divine, com mais casas quando é fração.
fn fmt_div(div: f64) -> String {
    if div >= 1.0 { format!("{div:.2} div") } else { format!("{div:.4} div") }
}

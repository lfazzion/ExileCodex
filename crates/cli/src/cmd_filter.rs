//! `exc filter gen|update`: filtro de itens baseado no NeverSink, com tiers pelos preços.

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::Subcommand;
use exc_core::economy::{PriceCache, default_cache_path};
use exc_core::filter::{self, FilterOptions};

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Gera o filtro (NeverSink + preços do cache + destaques da build)
    Gen {
        /// Rigidez 0 (soft) a 6 (uber-plus-strict)
        #[arg(long, default_value_t = filter::DEFAULT_STRICTNESS)]
        strictness: u8,
        /// Estilo do NeverSink (ex.: mythic, cobalt, darkmode); padrão: o original
        #[arg(long)]
        style: Option<String>,
        /// Bases em inglês que a build quer, separadas por vírgula
        #[arg(long)]
        bases: Option<String>,
        /// Únicos em inglês que a build quer, separados por vírgula
        #[arg(long)]
        uniques: Option<String>,
        /// Destaca qualquer item que valha pelo menos isto em exalted (0 desliga)
        #[arg(long, default_value_t = 900.0)]
        min_exalted: f64,
        /// ItemLevel mínimo para o destaque das bases
        #[arg(long)]
        min_ilvl: Option<u32>,
        /// Arquivo de saída (padrão: Documents\My Games\Path of Exile 2\ExileCodex.filter)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Baixa o NeverSink de novo se houver release mais nova
    Update {
        #[arg(long, default_value_t = filter::DEFAULT_STRICTNESS)]
        strictness: u8,
        #[arg(long)]
        style: Option<String>,
    },
}

fn split(s: &Option<String>) -> Vec<String> {
    s.as_deref()
        .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
        .unwrap_or_default()
}

pub fn run(a: Args, json: bool) -> Result<()> {
    match a.cmd {
        Cmd::Update { strictness, style } => {
            let r = filter::update(strictness, style.as_deref())?;
            if json {
                println!("{}", serde_json::to_string(&r)?);
            } else if r.updated {
                println!("NeverSink {} baixado ({})", r.latest, r.path);
            } else {
                println!("NeverSink {} já é a última versão", r.latest);
            }
        }
        Cmd::Gen { strictness, style, bases, uniques, min_exalted, min_ilvl, out } => {
            if strictness > 6 {
                bail!("--strictness deve ser de 0 a 6");
            }
            let path = default_cache_path();
            let cache = match PriceCache::load(&path) {
                Ok(c) if !c.is_stale(24 * 3600) => c,
                _ => {
                    let (c, _) = PriceCache::sync(None)?;
                    c.save(&path)?;
                    c
                }
            };
            let opt = FilterOptions {
                build_bases: split(&bases),
                build_uniques: split(&uniques),
                min_exalted_show: min_exalted,
                build_min_ilvl: min_ilvl,
                ..FilterOptions::default()
            };
            let out = out.unwrap_or_else(filter::default_output_path);
            let r = filter::generate(strictness, style.as_deref(), &cache, &opt, &out)?;
            if json {
                println!("{}", serde_json::to_string(&r)?);
            } else {
                println!(
                    "NeverSink {} (rigidez {}): {} tiers movidos ({} moedas/afins, {} únicos, +{} bases de únicos), destaques: {} bases, {} únicos, {} caros; {} Show/{} Hide, {} KB, {} ms -> {}. Obs.: filtros não afetam vendedores; selecione ExileCodex nas opções do jogo.",
                    r.version,
                    r.strictness,
                    r.moves.total(),
                    r.moves.currency_like,
                    r.moves.uniques,
                    r.moves.uniques_added,
                    r.highlights.build_bases,
                    r.highlights.build_uniques,
                    r.highlights.high_value_items,
                    r.show_blocks,
                    r.hide_blocks,
                    r.bytes / 1024,
                    r.elapsed_ms,
                    r.output
                );
            }
        }
    }
    Ok(())
}

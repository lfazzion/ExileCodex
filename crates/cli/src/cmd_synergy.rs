//! Subcomando `exc sinergias`: lista curta de sinergias mineradas dos dados do jogo.

use anyhow::{Context, Result};
use clap::ValueEnum;
use exc_pob::{install, synergy};

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Foco {
    Movimento,
    Gatilho,
    Todos,
}

#[derive(clap::Args)]
pub struct Args {
    /// movimento: um atributo escala dano e deslocamento; gatilho: laços que se realimentam
    #[arg(long, value_enum, default_value = "movimento")]
    foco: Foco,
    /// Quantos candidatos mostrar
    #[arg(long, default_value_t = 10)]
    top: usize,
    /// Mostra a cadeia completa e os textos originais de um candidato
    #[arg(long, value_name = "ID")]
    detalhe: Option<String>,
}

pub fn run(a: Args, json: bool) -> Result<()> {
    let dir = install::installed_dir().context("PoB não instalado; rode `exc build setup`")?;
    let m = synergy::mine(&synergy::load(&dir)?);

    if let Some(id) = &a.detalhe {
        let c = m
            .candidates
            .iter()
            .find(|c| c.id == *id)
            .or_else(|| m.candidates.iter().find(|c| c.id.contains(id.as_str())))
            .with_context(|| format!("candidato '{id}' não encontrado"))?;
        if json {
            println!("{}", serde_json::to_string(c)?);
            return Ok(());
        }
        println!("{} [{}] nota {:.0}\n{}", c.titulo, c.id, c.nota, c.resumo);
        c.cadeia.iter().for_each(|l| println!("  {l}"));
        c.alertas.iter().for_each(|l| println!("  ! {l}"));
        for e in &c.elos {
            println!("- {} | {} ({}): {}", e.papel, e.fonte, e.tipo, e.texto);
        }
        return Ok(());
    }

    let list = m.candidates.iter().filter(|c| a.foco == Foco::Todos || (c.foco == "movimento") == (a.foco == Foco::Movimento)).take(a.top);
    if json {
        let list: Vec<_> = list
            .map(|c| serde_json::json!({"id": c.id, "foco": c.foco, "nota": c.nota, "titulo": c.titulo, "resumo": c.resumo, "cadeia": c.cadeia, "alertas": c.alertas}))
            .collect();
        println!(
            "{}",
            serde_json::json!({"skills": m.skills, "suportes": m.supports, "efeitos": m.effects, "arestas": m.edges, "por_tipo": m.by_kind, "candidatos": list})
        );
        return Ok(());
    }
    println!("{} skills, {} suportes, {} efeitos, {} arestas. Triagem para revisar, não veredito.", m.skills, m.supports, m.effects, m.edges);
    for (i, c) in list.enumerate() {
        println!("{:>2}. {:>3.0} {} [{}]: {}", i + 1, c.nota, c.titulo, c.id, c.resumo);
        if let Some(w) = c.alertas.first().filter(|_| c.foco == "movimento") {
            println!("        ! {w}");
        }
    }
    println!("Detalhe: exc sinergias --detalhe <id>");
    Ok(())
}

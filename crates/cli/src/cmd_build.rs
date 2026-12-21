//! Subcomando `exc build`: calcula e compara builds com o Path of Building PoE2 headless.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use exc_pob::{Pob, install};
use serde_json::json;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    cmd: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Baixa o Path of Building PoE2 (só o necessário, ~12 MB na rede) para %LOCALAPPDATA%\ExileCodex\pob
    Setup {
        /// Tag do GitHub (padrão: a fixada nesta versão do exc)
        #[arg(long)]
        tag: Option<String>,
        /// Usa a release mais recente do PoB
        #[arg(long)]
        latest: bool,
    },
    /// Calcula uma build: código do PoB (pobb.in/pastebin), arquivo .xml ou arquivo com o código
    Calc {
        build: String,
        /// Mostra todas as estatísticas da barra lateral do PoB, com rótulos
        #[arg(long)]
        all: bool,
    },
    /// Diferença de estatísticas entre duas builds (B menos A)
    Diff { a: String, b: String },
    /// E se? Aplica mudanças na build e mostra a diferença
    Whatif {
        build: String,
        /// Aloca o nó (id da árvore; acha o caminho mais curto). Repetível
        #[arg(long = "add-node")]
        add_node: Vec<u32>,
        /// Desaloca o nó e os que dependem dele. Repetível
        #[arg(long = "remove-node")]
        remove_node: Vec<u32>,
        /// Equipa item: SLOT=arquivo (texto do item em inglês, formato PoB/Ctrl+C). Ex.: "Weapon 1=espada.txt"
        #[arg(long = "item")]
        item: Vec<String>,
        /// Esvazia o slot. Repetível
        #[arg(long = "remove-item")]
        remove_item: Vec<String>,
        /// Novo grupo de gemas que vira a principal: "Fireball,Controlled Destruction,..." (nomes em inglês; ativa primeiro)
        #[arg(long = "gems")]
        gems: Option<String>,
        /// Nível das gemas do --gems (padrão: máximo normal)
        #[arg(long = "gem-level")]
        gem_level: Option<u32>,
        /// Remove o grupo de gemas N
        #[arg(long = "remove-skill")]
        remove_skill: Vec<u32>,
        /// Habilidade principal: GRUPO ou GRUPO.HABILIDADE (1-based, veja `exc build skills`)
        #[arg(long = "skill")]
        skill: Option<String>,
    },
    /// Ordena nós candidatos (da busca na árvore ou da lista) pelo ganho que dão à build
    Rank {
        build: String,
        /// Texto da busca na árvore (como em `tree search`) para escolher os candidatos
        #[arg(long)]
        search: Option<String>,
        /// Ids de nós candidatos, separados por vírgula
        #[arg(long, value_delimiter = ',')]
        nodes: Vec<u32>,
        /// Máximo de candidatos medidos (cada um custa ~0,2 s)
        #[arg(long, default_value_t = 25)]
        limit: usize,
        /// Estatística de ordenação (nome interno do PoB: CombinedDPS, TotalEHP, Life, EnergyShield...)
        #[arg(long, default_value = "CombinedDPS")]
        by: String,
        /// Quantos mostrar
        #[arg(short, default_value_t = 10)]
        n: usize,
    },
    /// Lista os grupos de gemas da build e a habilidade principal
    Skills { build: String },
    /// Busca na árvore passiva
    Tree {
        #[command(subcommand)]
        cmd: TreeSub,
    },
    /// Converte uma build (código ou .xml) para o código de importação do PoB, ou para XML com --xml
    Export {
        build: String,
        /// Imprime o XML em vez do código
        #[arg(long)]
        xml: bool,
    },
    /// Executa Lua no PoB (depuração)
    #[command(hide = true)]
    Lua { code: String, build: Option<String> },
}

#[derive(Subcommand)]
enum TreeSub {
    /// Procura nós por nome ou texto do efeito (todos os termos, sem diferenciar maiúsculas; em inglês)
    Search {
        text: String,
        /// Máximo de resultados
        #[arg(short, default_value_t = 15)]
        n: usize,
        /// Build para medir a distância (nós a alocar) e marcar o que já está alocado
        #[arg(long)]
        build: Option<String>,
        /// Classe base se não houver --build (em inglês, ex. Witch)
        #[arg(long, default_value = "")]
        class: String,
    },
}

pub fn run(a: Args, json: bool) -> Result<()> {
    match a.cmd {
        Sub::Setup { tag, latest } => setup(tag, latest, json),
        Sub::Calc { build, all } => {
            let text = input(&build)?;
            let pob = open()?;
            let t = std::time::Instant::now();
            pob.load_auto(&text)?;
            if timing() {
                eprintln!("[tempo] carregar build: {:.2?}", t.elapsed());
            }
            let snap = Snap::take(&pob)?;
            if json {
                println!("{}", snap.to_json(&pob)?);
            } else if all {
                println!("{}", snap.head());
                for d in &snap.display {
                    println!("{:28} {}", d.label, num(d.value));
                }
            } else {
                println!("{}", snap.head());
                println!("{}", snap.line());
            }
            Ok(())
        }
        Sub::Diff { a, b } => {
            let (ta, tb) = (input(&a)?, input(&b)?);
            let pob = open()?;
            pob.load_auto(&ta)?;
            let sa = Snap::take(&pob)?;
            pob.load_auto(&tb)?;
            let sb = Snap::take(&pob)?;
            print_diff(&sa, &sb, json)
        }
        Sub::Whatif { build, add_node, remove_node, item, remove_item, gems, gem_level, remove_skill, skill } => {
            let text = input(&build)?;
            let mut items = Vec::new();
            for it in &item {
                let (slot, file) = it.split_once('=').with_context(|| format!("--item espera SLOT=arquivo, recebi '{it}'"))?;
                let body = std::fs::read_to_string(file).with_context(|| format!("lendo {file}"))?;
                items.push((slot.trim().to_string(), body));
            }
            let skill = skill.map(|s| parse_skill(&s)).transpose()?;
            let pob = open()?;
            pob.load_auto(&text)?;
            let before = Snap::take(&pob)?;
            let mut notes = Vec::new();
            if !remove_node.is_empty() {
                notes.push(format!("-{} nós", pob.deallocate_nodes(&remove_node)?));
            }
            if !add_node.is_empty() {
                notes.push(format!("+{} nós", pob.allocate_nodes(&add_node)?));
            }
            for slot in &remove_item {
                pob.unequip(slot)?;
                notes.push(format!("{slot} vazio"));
            }
            for (slot, body) in &items {
                let name = pob.equip_item(slot, body)?;
                notes.push(format!("{slot}: {name}"));
            }
            for g in &remove_skill {
                pob.remove_skill(*g)?;
                notes.push(format!("-grupo {g}"));
            }
            if let Some(g) = &gems {
                let list: Vec<String> = g.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                let idx = pob.add_skill(&list, gem_level)?;
                notes.push(format!("grupo {idx}: {}", list.join(" + ")));
            }
            if let Some((g, s)) = skill {
                pob.set_main_skill(g, s)?;
                notes.push(format!("skill {g}{}", s.map(|s| format!(".{s}")).unwrap_or_default()));
            }
            let after = Snap::take(&pob)?;
            if !json {
                println!("mudanças: {}", notes.join(", "));
            }
            print_diff(&before, &after, json)
        }
        Sub::Rank { build, search, nodes, limit, by, n } => rank(build, search, nodes, limit, by, n, json),
        Sub::Skills { build } => {
            let text = input(&build)?;
            let pob = open()?;
            pob.load_auto(&text)?;
            let info = pob.info()?;
            let groups = pob.skills()?;
            if json {
                println!("{}", json!({ "main_group": info.group, "groups": groups }));
            } else {
                for g in &groups {
                    let mark = if g.index == info.group { "*" } else { " " };
                    println!("{mark}{:>2}. {}{}", g.index, g.gems, if g.enabled { "" } else { "  (desligado)" });
                    println!("      ativas: {}", g.active);
                }
            }
            Ok(())
        }
        Sub::Tree { cmd: TreeSub::Search { text, n, build, class } } => {
            let src = build.map(|b| input(&b)).transpose()?;
            let pob = open()?;
            match src {
                Some(t) => pob.load_auto(&t)?,
                None => pob.new_build(&class, "", 1)?,
            }
            let hits = pob.tree_search(&text, n)?;
            if json {
                println!("{}", serde_json::to_string(&hits)?);
            } else if hits.is_empty() {
                println!("nenhum nó para '{text}'");
            } else {
                for h in &hits {
                    let st = if h.alloc { "[alocado]".to_string() } else if h.dist >= 0 { format!("[+{}]", h.dist) } else { String::new() };
                    let asc = if h.asc.is_empty() { String::new() } else { format!(" ({})", h.asc) };
                    println!("{} {}{} {} {}: {}", h.id, h.name, asc, h.kind, st, h.stats);
                }
            }
            Ok(())
        }
        Sub::Export { build, xml } => {
            let text = input(&build)?;
            let pob = open()?;
            pob.load_auto(&text)?;
            println!("{}", if xml { pob.export_xml()? } else { pob.export_code()? });
            Ok(())
        }
        Sub::Lua { code, build } => {
            let src = build.map(|b| input(&b)).transpose()?;
            let pob = open()?;
            if let Some(t) = src {
                pob.load_auto(&t)?;
            }
            println!("{}", pob.eval(&code)?);
            Ok(())
        }
    }
}

fn parse_skill(s: &str) -> Result<(u32, Option<u32>)> {
    let (g, k) = match s.split_once('.') {
        Some((g, k)) => (g, Some(k)),
        None => (s, None),
    };
    Ok((g.parse().context("--skill espera GRUPO ou GRUPO.HABILIDADE")?, k.map(str::parse).transpose().context("habilidade inválida")?))
}

fn setup(tag: Option<String>, latest: bool, json: bool) -> Result<()> {
    let tag = if latest { Some(install::latest_tag()?) } else { tag };
    let rep = install::setup(tag.as_deref(), &|d, t| {
        if !json {
            eprint!("\rbaixando {d}/{t}");
        }
    })?;
    if !json {
        eprintln!();
    }
    if json {
        println!(
            "{}",
            json!({"tag": rep.tag, "dir": rep.dir, "files": rep.files, "downloaded_files": rep.downloaded_files, "downloaded_bytes": rep.bytes, "secs": rep.secs})
        );
    } else {
        println!(
            "PoB {} em {} ({} arquivos; baixou {} arquivos, {:.1} MB, em {:.1}s)",
            rep.tag,
            rep.dir.display(),
            rep.files,
            rep.downloaded_files,
            rep.bytes as f64 / 1e6,
            rep.secs
        );
    }
    Ok(())
}

/// Argumento de build: código, XML ou arquivo. Lido ANTES de abrir o PoB (que muda o diretório atual).
fn input(arg: &str) -> Result<String> {
    let t = arg.trim();
    if !t.contains('\n') && !t.starts_with('<') && Path::new(t).is_file() {
        return Ok(std::fs::read_to_string(t).with_context(|| format!("lendo {t}"))?);
    }
    Ok(t.to_string())
}

fn timing() -> bool {
    std::env::var_os("EXC_TIME").is_some()
}

fn open() -> Result<Pob> {
    let dir: PathBuf = match install::installed_dir() {
        Some(d) => d,
        None => bail!("PoB não instalado; rode `exc build setup`"),
    };
    let t = std::time::Instant::now();
    let p = Pob::open(&dir)?;
    if timing() {
        eprintln!("[tempo] abrir PoB: {:.2?}", t.elapsed());
    }
    Ok(p)
}

struct Snap {
    info: exc_pob::Info,
    display: Vec<exc_pob::DisplayStat>,
    raw: BTreeMap<String, f64>,
}

impl Snap {
    fn take(pob: &Pob) -> Result<Snap> {
        Ok(Snap { info: pob.info()?, display: pob.display_stats()?, raw: pob.stats()? })
    }

    fn g(&self, k: &str) -> f64 {
        self.raw.get(k).copied().unwrap_or(0.0)
    }

    fn head(&self) -> String {
        let i = &self.info;
        let asc = if i.ascend.is_empty() || i.ascend == "None" { String::new() } else { format!("/{}", i.ascend) };
        format!("{}{} nv{} | {} | {} pts | árvore {}", i.class, asc, i.level, if i.skill.is_empty() { "sem skill" } else { &i.skill }, i.points, i.tree)
    }

    fn line(&self) -> String {
        let dps = self.g("CombinedDPS").max(self.g("TotalDPS"));
        let mut s = format!(
            "DPS {} (dano {} x {}/s, crit {}%) | vida {} ES {} mana {} spirit {} | EHP {} | res {}/{}/{}/{} | armadura {} evasão {} bloqueio {}% | mov +{}%",
            num(dps),
            num(self.g("AverageDamage")),
            num(self.g("Speed")),
            num(self.g("CritChance")),
            num(self.g("Life")),
            num(self.g("EnergyShield")),
            num(self.g("Mana")),
            num(self.g("Spirit")),
            num(self.g("TotalEHP")),
            num(self.g("FireResist")),
            num(self.g("ColdResist")),
            num(self.g("LightningResist")),
            num(self.g("ChaosResist")),
            num(self.g("Armour")),
            num(self.g("Evasion")),
            num(self.g("BlockChance")),
            num(((self.g("EffectiveMovementSpeedMod") - 1.0) * 100.0).round()),
        );
        if self.g("TotalDot") > 0.0 {
            s.push_str(&format!(" | dot {}", num(self.g("TotalDot"))));
        }
        s
    }

    fn to_json(&self, pob: &Pob) -> Result<String> {
        let _ = pob;
        let disp: Vec<_> = self.display.iter().map(|d| json!({"stat": d.stat, "label": d.label, "value": d.value})).collect();
        Ok(serde_json::to_string(&json!({"info": self.info, "display": disp, "stats": self.raw}))?)
    }
}

fn print_diff(a: &Snap, b: &Snap, json: bool) -> Result<()> {
    let mut rows = Vec::new();
    // Barra lateral do PoB (com rótulo), na ordem dela; depois chaves cruas que mudaram e não estão lá.
    let bmap: BTreeMap<&str, f64> = b.display.iter().map(|d| (d.stat.as_str(), d.value)).collect();
    let amap: BTreeMap<&str, f64> = a.display.iter().map(|d| (d.stat.as_str(), d.value)).collect();
    let mut seen = std::collections::HashSet::new();
    for d in a.display.iter().chain(b.display.iter()) {
        if !seen.insert(d.stat.as_str()) {
            continue;
        }
        let (x, y) = (amap.get(d.stat.as_str()).copied().unwrap_or(0.0), bmap.get(d.stat.as_str()).copied().unwrap_or(0.0));
        if (x - y).abs() > 1e-9 * x.abs().max(1.0) {
            rows.push((d.label.clone(), x, y));
        }
    }
    if json {
        let r: Vec<_> = rows
            .iter()
            .map(|(l, x, y)| json!({"label": l, "a": x, "b": y, "delta": y - x, "pct": if *x != 0.0 { Some((y - x) / x.abs() * 100.0) } else { None }}))
            .collect();
        println!("{}", serde_json::to_string(&json!({"a": a.info, "b": b.info, "changes": r}))?);
        return Ok(());
    }
    if rows.is_empty() {
        println!("sem diferença nas estatísticas");
    }
    for (l, x, y) in rows {
        let d = y - x;
        let pct = if x != 0.0 { format!(" ({:+.1}%)", d / x.abs() * 100.0) } else { String::new() };
        println!("{:28} {} -> {}  {}{}", l, num(x), num(y), signed(d), pct);
    }
    Ok(())
}

fn signed(v: f64) -> String {
    format!("{}{}", if v >= 0.0 { "+" } else { "-" }, num(v.abs()))
}

/// Número curto: 1,23m / 12,3k / 123 / 1,5.
fn num(v: f64) -> String {
    let a = v.abs();
    let s = if a >= 1e6 {
        format!("{:.2}m", v / 1e6)
    } else if a >= 1e4 {
        format!("{:.1}k", v / 1e3)
    } else if a >= 100.0 || v.fract().abs() < 1e-9 {
        format!("{:.0}", v)
    } else if a >= 10.0 {
        format!("{:.1}", v)
    } else {
        format!("{:.2}", v)
    };
    if s.contains('.') && !s.ends_with(['m', 'k']) { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

fn rank(build: String, search: Option<String>, mut nodes: Vec<u32>, limit: usize, by: String, n: usize, json: bool) -> Result<()> {
    let text = input(&build)?;
    let pob = open()?;
    pob.load_auto(&text)?;
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    if let Some(q) = &search {
        for h in pob.tree_search(q, limit * 4)? {
            if !h.alloc && h.dist >= 0 && h.kind != "ClassStart" {
                names.insert(h.id, format!("{}: {}", h.name, h.stats));
                if !nodes.contains(&h.id) {
                    nodes.push(h.id);
                }
            }
        }
    }
    if nodes.is_empty() {
        bail!("nenhum candidato: use --search TEXTO ou --nodes ID,ID");
    }
    nodes.truncate(limit);
    const KEYS: [&str; 6] = ["CombinedDPS", "TotalEHP", "Life", "EnergyShield", "Mana", "Spirit"];
    let mut keys: Vec<&str> = KEYS.to_vec();
    if !keys.contains(&by.as_str()) {
        keys.push(&by);
    }
    let base = pob.stats()?;
    let b = |k: &str| base.get(k).copied().unwrap_or(0.0);
    let mut rows = pob.rank_nodes(&nodes, &keys)?;
    let gain = |r: &exc_pob::RankRow| (r.stats.get(&by).copied().unwrap_or(0.0) - b(&by)) / r.cost.max(1) as f64;
    rows.sort_by(|x, y| gain(y).total_cmp(&gain(x)));
    rows.truncate(n);
    if json {
        let out: Vec<_> = rows
            .iter()
            .map(|r| json!({"id": r.id, "name": names.get(&r.id), "cost": r.cost, "stats": r.stats, "base": keys.iter().map(|k| (k.to_string(), b(k))).collect::<BTreeMap<_, _>>()}))
            .collect();
        println!("{}", serde_json::to_string(&out)?);
        return Ok(());
    }
    println!("base: {by} {} (ordenado por ganho de {by} por nó)", num(b(&by)));
    for r in &rows {
        let d = |k: &str| {
            let (x, y) = (b(k), r.stats.get(k).copied().unwrap_or(0.0));
            if x != 0.0 { let p = (y - x) / x.abs() * 100.0; if p.abs() < 0.05 { String::new() } else { format!("{} {:+.1}%", short(k), p) } } else if y != 0.0 { format!("{} {}", short(k), signed(y)) } else { String::new() }
        };
        let parts: Vec<String> = KEYS.iter().map(|k| d(k)).filter(|s| !s.is_empty()).collect();
        println!("{} (+{} nós) {} | {}", r.id, r.cost, names.get(&r.id).map(String::as_str).unwrap_or(""), parts.join(", "));
    }
    Ok(())
}

fn short(k: &str) -> &str {
    match k {
        "CombinedDPS" => "DPS",
        "TotalEHP" => "EHP",
        "EnergyShield" => "ES",
        k => k,
    }
}

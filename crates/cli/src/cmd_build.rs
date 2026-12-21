//! Subcomando `exc build`: calcula e compara builds com o Path of Building PoE2 headless.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use exc_pob::service::{Req, Service, WhatifReq};
use exc_pob::{Pob, daemon, install};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

#[derive(clap::Args)]
pub struct Args {
    /// Não usa o daemon do PoB: abre o PoB neste processo (2 a 4 s por chamada)
    #[arg(long, global = true)]
    no_daemon: bool,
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
    /// Roda o daemon do PoB neste terminal (normalmente ele é iniciado sozinho, em segundo plano)
    Serve {
        #[arg(long, hide = true)]
        stamp: Option<String>,
    },
    /// Encerra o daemon do PoB
    Stop,
    /// Mostra se o daemon do PoB está rodando
    Status,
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
    let eng = Engine::new(a.no_daemon);
    match a.cmd {
        Sub::Setup { tag, latest } => {
            // O daemon segura os arquivos do PoB antigo: sai antes de trocar.
            let _ = daemon::stop();
            setup(tag, latest, json)
        }
        Sub::Serve { stamp } => {
            let dir = install::installed_dir().context("PoB não instalado; rode `exc build setup`")?;
            daemon::serve(stamp, &dir)
        }
        Sub::Stop => {
            let was = daemon::stop()?;
            if json {
                println!("{}", json!({"stopped": was}));
            } else {
                println!("{}", if was { "daemon encerrado" } else { "daemon não estava rodando" });
            }
            Ok(())
        }
        Sub::Status => {
            let st = daemon::status()?;
            if json {
                println!("{}", json!({"running": st.is_some(), "daemon": st}));
            } else if let Some(s) = st {
                println!("daemon rodando: pid {}, ligado há {}s", s["pid"], s["up_secs"]);
            } else {
                println!("daemon parado");
            }
            Ok(())
        }
        Sub::Calc { build, all } => {
            let text = input(&build)?;
            let t = std::time::Instant::now();
            let snap = eng.snaps(vec![text])?.remove(0);
            if timing() {
                eprintln!("[tempo] carregar e calcular: {:.2?}", t.elapsed());
            }
            if json {
                println!("{}", snap.to_json()?);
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
            let texts = vec![input(&a)?, input(&b)?];
            let mut s = eng.snaps(texts)?;
            let sb = s.pop().context("resposta incompleta")?;
            let sa = s.pop().context("resposta incompleta")?;
            print_diff(&sa, &sb, json)
        }
        Sub::Whatif { build, add_node, remove_node, item, remove_item, gems, gem_level, remove_skill, skill } => {
            let text = input(&build)?;
            let mut items = Vec::new();
            for it in &item {
                let (slot, file) = it.split_once('=').with_context(|| format!("--item espera SLOT=arquivo, recebi '{it}'"))?;
                let body = std::fs::read_to_string(file).with_context(|| format!("lendo {file}"))?;
                items.push((slot.trim().to_string(), to_english_item(&body, slot.trim())?));
            }
            let skill = skill.map(|s| parse_skill(&s)).transpose()?;
            let gems = gems.map(|g| g.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>());
            let req = Req::Whatif(WhatifReq { build: text, add_node, remove_node, items, remove_item, gems, gem_level, remove_skill, skill });
            let r: WhatifOut = eng.ask(&req)?;
            if !json {
                println!("mudanças: {}", r.notes.join(", "));
            }
            print_diff(&Snap::from(r.before), &Snap::from(r.after), json)
        }
        Sub::Rank { build, search, nodes, limit, by, n } => rank(&eng, build, search, nodes, limit, by, n, json),
        Sub::Skills { build } => {
            let text = input(&build)?;
            let r: SkillsOut = eng.ask(&Req::Skills { build: text })?;
            let (info, groups) = (r.info, r.groups);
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
            let src = match build {
                Some(b) => input(&b)?,
                None => format!("new:{}@1", class.trim()),
            };
            let hits: Vec<exc_pob::NodeHit> = eng.ask(&Req::TreeSearch { build: src, text: text.clone(), n })?;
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
            let s: String = eng.ask(&Req::Export { build: text, xml })?;
            println!("{s}");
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

#[derive(serde::Deserialize)]
struct WhatifOut {
    before: exc_pob::Snap,
    after: exc_pob::Snap,
    notes: Vec<String>,
}

#[derive(serde::Deserialize)]
struct SkillsOut {
    info: exc_pob::Info,
    groups: Vec<exc_pob::SkillGroup>,
}

#[derive(serde::Deserialize)]
struct RankOut {
    base: BTreeMap<String, f64>,
    rows: Vec<exc_pob::RankRow>,
}

/// Executa os pedidos no daemon (iniciado sob demanda) ou, se não der, neste processo.
struct Engine {
    use_daemon: bool,
    local: std::cell::RefCell<Option<Service>>,
}

impl Engine {
    fn new(no_daemon: bool) -> Engine {
        let off = no_daemon || std::env::var_os("EXC_NO_DAEMON").is_some();
        Engine { use_daemon: !off, local: std::cell::RefCell::new(None) }
    }

    fn call(&self, req: &Req) -> Result<Value> {
        if self.use_daemon {
            let t = std::time::Instant::now();
            match daemon::call(req, true) {
                Ok(v) => {
                    if timing() {
                        eprintln!("[tempo] daemon: {:.2?}", t.elapsed());
                    }
                    return Ok(v);
                }
                // O daemon atendeu e o pedido falhou: o modo em processo daria o mesmo erro.
                Err(daemon::CallError::Remote(e)) => return Err(e),
                // Falha de pipe, versão ou início: cai para o modo em processo.
                Err(e) => {
                    if timing() {
                        eprintln!("[tempo] daemon falhou ({e}); usando modo em processo");
                    }
                }
            }
        }
        let mut local = self.local.borrow_mut();
        if local.is_none() {
            let dir = install::installed_dir().context("PoB não instalado; rode `exc build setup`")?;
            let t = std::time::Instant::now();
            *local = Some(Service::open(&dir)?);
            if timing() {
                eprintln!("[tempo] abrir PoB: {:.2?}", t.elapsed());
            }
        }
        local.as_mut().expect("aberto acima").handle(req)
    }

    fn ask<T: DeserializeOwned>(&self, req: &Req) -> Result<T> {
        Ok(serde_json::from_value(self.call(req)?).context("resposta inesperada")?)
    }

    fn snaps(&self, builds: Vec<String>) -> Result<Vec<Snap>> {
        let v: Vec<exc_pob::Snap> = self.ask(&Req::Snap { builds })?;
        Ok(v.into_iter().map(Snap::from).collect())
    }
}

/// Item em pt-BR vira texto do PoB em inglês (o daemon só recebe inglês); inglês passa direto.
fn to_english_item(body: &str, slot: &str) -> Result<String> {
    use exc_core::item::{self, Lang};
    use exc_core::names::{NameMap, default_names_path};
    use exc_core::trade::StatDb;
    let parsed = match item::parse(body) {
        Ok(it) if it.lang != Lang::En => it,
        _ => return Ok(body.to_string()),
    };
    let path = default_names_path("pt");
    let max_age = 7 * 24 * 3600;
    let names = match NameMap::load(&path) {
        Ok(m) if exc_core::economy::now_secs().saturating_sub(m.fetched_at) < max_age => m,
        _ => {
            let m = NameMap::build("pt")?;
            m.save(&path)?;
            m
        }
    };
    let (pt, en) = (StatDb::load_or_fetch("pt")?, StatDb::load_or_fetch("en")?);
    let (text, missing) = exc_core::pob_item::to_pob_text(&parsed, &names, &pt, &en)?;
    if !missing.is_empty() {
        eprintln!("aviso: {slot}: {} linha(s) sem tradução, omitidas: {}", missing.len(), missing.join(" | "));
    }
    Ok(text)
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
    fn from_parts(s: exc_pob::Snap) -> Snap {
        Snap { info: s.info, display: s.display, raw: s.raw }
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

    fn to_json(&self) -> Result<String> {
        let disp: Vec<_> = self.display.iter().map(|d| json!({"stat": d.stat, "label": d.label, "value": d.value})).collect();
        Ok(serde_json::to_string(&json!({"info": self.info, "display": disp, "stats": self.raw}))?)
    }
}

impl From<exc_pob::Snap> for Snap {
    fn from(s: exc_pob::Snap) -> Snap {
        Snap::from_parts(s)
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

fn rank(eng: &Engine, build: String, search: Option<String>, mut nodes: Vec<u32>, limit: usize, by: String, n: usize, json: bool) -> Result<()> {
    let text = input(&build)?;
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    if let Some(q) = &search {
        let hits: Vec<exc_pob::NodeHit> = eng.ask(&Req::TreeSearch { build: text.clone(), text: q.clone(), n: limit * 4 })?;
        for h in hits {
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
    let RankOut { base, mut rows } = eng.ask(&Req::RankNodes { build: text, ids: nodes, keys: keys.iter().map(|k| k.to_string()).collect() })?;
    let b = |k: &str| base.get(k).copied().unwrap_or(0.0);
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

//! Subcomando `exc build`: calcula e compara builds com o Path of Building PoE2 headless.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use exc_pob::optimize::{Objective, OptParams, Record, Work};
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
    /// Benchmark de força: configuração padrão igual para todas (descarta a Configuration da build), ranking e métricas
    Bench {
        /// Códigos de build (pobb.in, poe.ninja "Path of Building export"), URLs do pobb.in/pastebin, arquivos .xml, ou new:Classe/Ascendência@nível
        sources: Vec<String>,
        /// Arquivo de texto com uma fonte por linha (linhas vazias e # são ignoradas)
        #[arg(long)]
        lista: Option<PathBuf>,
        /// pinnacle (chefe), mapping (raro de mapa nível 79) ou both
        #[arg(long, default_value = "both")]
        perfil: String,
        /// Ordem do ranking: forca (DPS x resistência), clear (mapas/h estimados) ou ambos
        #[arg(long, default_value = "forca")]
        ordenar: String,
    },
    /// Otimizador: suportes, árvore, trocas e atributos para uma habilidade, com equipamento-modelo barato
    Otimizar {
        /// Classe/Ascendência@nível, em inglês. Ex.: Witch/Infernalist@90
        classe: String,
        /// Habilidade principal (nome da gema em inglês). Ex.: Fireball
        skill: String,
        #[command(flatten)]
        opts: OptArgs,
        /// Largura do feixe na árvore
        #[arg(long, default_value_t = 3)]
        feixe: usize,
        /// Distância máxima (nós) até um notável candidato
        #[arg(long, default_value_t = 8)]
        dist: u32,
        /// Limite de avaliações na árvore
        #[arg(long, default_value_t = 20000)]
        max_aval: usize,
        /// Rodadas de troca de notáveis depois da árvore
        #[arg(long, default_value_t = 6)]
        trocas: usize,
    },
    /// Otimiza todas as habilidades em todas as ascendências, em processos paralelos, e ranqueia
    OtimizarTudo {
        #[command(flatten)]
        opts: OptArgs,
        /// Só estas classes ou ascendências (em inglês, separadas por vírgula)
        #[arg(long, value_delimiter = ',')]
        classes: Vec<String>,
        /// Só estas habilidades (em inglês, separadas por vírgula)
        #[arg(long, value_delimiter = ',')]
        skills: Vec<String>,
        /// Nível do personagem
        #[arg(long, default_value_t = 90)]
        nivel: u32,
        /// Processos em paralelo (padrão: núcleos físicos - 2)
        #[arg(long)]
        workers: Option<usize>,
        /// Linhas do ranking final
        #[arg(long, default_value_t = 15)]
        top: usize,
        /// Quantos códigos do PoB imprimir (todos ficam no arquivo de resultados)
        #[arg(long, default_value_t = 3)]
        codigos: usize,
        /// Arquivo de resultados (padrão: %LOCALAPPDATA%\ExileCodex\otimizar\resultados.jsonl); o que já está nele é pulado
        #[arg(long)]
        saida: Option<PathBuf>,
    },
    /// Trabalhador do otimizar-tudo: pedidos em JSON na entrada, respostas na saída
    #[command(hide = true)]
    OtimizarWorker,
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

/// Opções comuns ao `otimizar` e ao `otimizar-tudo`.
#[derive(clap::Args)]
struct OptArgs {
    /// O que maximizar: dps (pinnacle), forca (DPS x resistência), clear (mapas/h estimados) ou ambos
    #[arg(long, default_value = "dps")]
    objetivo: String,
    /// Máximo de suportes
    #[arg(long, default_value_t = 5)]
    suportes: usize,
    /// EHP mínimo (abaixo dele o objetivo é penalizado)
    #[arg(long, default_value_t = 0.0)]
    ehp_min: f64,
    /// Menor golpe máximo mínimo
    #[arg(long, default_value_t = 0.0)]
    golpe_min: f64,
    /// Árvore gulosa e menos trocas (para varrer muitas combinações)
    #[arg(long)]
    rapido: bool,
    /// Sem o equipamento-modelo (build pelada)
    #[arg(long)]
    sem_equip: bool,
}

impl OptArgs {
    fn params(&self) -> Result<OptParams> {
        Ok(OptParams {
            objective: Objective::parse(&self.objetivo)?,
            max_supports: self.suportes,
            ehp_min: self.ehp_min,
            min_hit: self.golpe_min,
            gear: !self.sem_equip,
            ..OptParams::default()
        })
    }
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
        Sub::Bench { sources, lista, perfil, ordenar } => bench(&eng, sources, lista, &perfil, &ordenar, json),
        Sub::Otimizar { classe, skill, opts, feixe, dist, max_aval, trocas } => {
            let (cls, lvl) = classe.split_once('@').unwrap_or((&classe, "90"));
            let (cls, asc) = cls.split_once('/').unwrap_or((cls, ""));
            let mut p = opts.params()?;
            p.class = cls.trim().to_string();
            p.ascend = asc.trim().to_string();
            p.level = lvl.trim().parse().context("nível inválido (Classe/Ascendência@nível)")?;
            p.skill = skill.trim().to_string();
            (p.beam, p.max_dist, p.max_evals, p.swaps) = (feixe, dist, max_aval, trocas);
            if opts.rapido {
                p.rapido();
            }
            otimizar(&p, json)
        }
        Sub::OtimizarTudo { opts, classes, skills, nivel, workers, top, codigos, saida } => {
            let mut p = opts.params()?;
            p.level = nivel;
            if opts.rapido {
                p.rapido();
            }
            otimizar_tudo(Batch { params: p, classes, skills, workers, top, codes: codigos, out: saida }, json)
        }
        Sub::OtimizarWorker => worker(),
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

/// `exc build bench`: mesma configuração para todas as builds (ver `exc_pob::bench`), métricas por perfil e ranking.
fn bench(eng: &Engine, sources: Vec<String>, lista: Option<PathBuf>, perfil: &str, ordenar: &str, json: bool) -> Result<()> {
    use exc_pob::bench::{self as pb, BenchBuild, RawBench};

    let profiles = pb::profiles_for(perfil)?;
    let names: Vec<String> = profiles.iter().map(|p| p.name.to_string()).collect();
    let mut args = sources;
    if let Some(f) = &lista {
        let text = std::fs::read_to_string(f).with_context(|| format!("lendo {}", f.display()))?;
        args.extend(pb::list_lines(&text));
    }
    if args.is_empty() {
        bail!("nenhuma build: passe códigos, URLs do pobb.in, arquivos ou new:... (ou --lista arquivo)");
    }
    // Tudo é lido ANTES de abrir o PoB em processo (ele muda o diretório atual).
    let t0 = std::time::Instant::now();
    let mut srcs = Vec::new();
    let mut errors: Vec<(String, String)> = Vec::new();
    for a in &args {
        match pb::resolve_source(a) {
            Ok(s) => srcs.push(s),
            Err(e) => errors.push((a.chars().take(60).collect(), format!("{e:#}"))),
        }
    }
    if timing() {
        eprintln!("[tempo] fontes: {:.2?}", t0.elapsed());
    }
    let mut results: Vec<BenchBuild> = Vec::new();
    let total = srcs.len();
    for (i, s) in srcs.iter().enumerate() {
        if !json && total > 1 {
            eprint!("\r[{}/{}] {:<40}", i + 1, total, s.label.chars().take(40).collect::<String>());
        }
        match eng.ask::<RawBench>(&Req::Bench { build: s.text.clone(), profiles: names.clone() }) {
            Ok(raw) => results.push(BenchBuild::from_raw(&s.label, raw)),
            Err(e) => errors.push((s.label.clone(), format!("{e:#}"))),
        }
    }
    if !json && total > 1 {
        eprint!("\r{:<60}\r", "");
    }
    if timing() {
        eprintln!("[tempo] bench de {} build(s): {:.2?}", total, t0.elapsed());
    }
    if results.is_empty() {
        for (s, e) in &errors {
            eprintln!("falhou: {s}: {e}");
        }
        bail!("nenhuma build pôde ser calculada");
    }
    let order = pb::Order::parse(ordenar)?;
    let mode = pb::rank_by(&mut results, order);

    if json {
        let cfg_profiles: Vec<Value> = profiles
            .iter()
            .map(|p| json!({"name": p.name, "label": p.label, "input": p.to_lua_json()["input"]}))
            .collect();
        let out = json!({
            "config": {"reset": pb::RESET_NOTE, "profiles": cfg_profiles, "defaults_kept": pb::KEPT_DEFAULTS},
            "score": {
                "mode": mode,
                "formula": "sqrt(p_dps * sqrt(p_ehp * p_min_hit)) + 2% * p_move",
                "min_set_for_percentile": pb::MIN_SET,
                "reference_half_points": {"dps": pb::REF_DPS, "ehp": pb::REF_EHP, "min_hit": pb::REF_MIN_HIT, "move_pct": pb::REF_MOVE, "clear": pb::REF_CLEAR},
                "order": ordenar,
                "both": "sqrt(score * clear_pct)",
                "clear_formula": pb::CLEAR_FORMULA,
            },
            "ranking": results,
            "errors": errors.iter().map(|(s, e)| json!({"source": s, "error": e})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string(&out)?);
        return Ok(());
    }

    println!("config: {}", pb::RESET_NOTE);
    for p in &profiles {
        println!("config {}: {} -- {}", p.name, p.describe(), p.label);
    }
    println!("config padrão do PoB mantido: {}", pb::KEPT_DEFAULTS.join("; "));
    let n = results.len();
    if mode == "percentil" {
        println!("score ({mode} em {n} builds): sqrt(DPS% x sqrt(EHP% x golpe-mín%)) + 2% x mov%; 100 = melhor do conjunto");
    } else {
        println!(
            "score (referência fixa, {n} build(s) < {}): 50 pts = DPS {} | EHP {} | golpe-mín {} | mov +{}%",
            pb::MIN_SET,
            num(pb::REF_DPS),
            num(pb::REF_EHP),
            num(pb::REF_MIN_HIT),
            num(pb::REF_MOVE)
        );
    }
    let primary = if profiles.iter().any(|p| p.name == "pinnacle") { "pinnacle" } else { "mapping" };
    println!("perfil do score: {primary}; ordem: {ordenar}; {} (perfil mapping)", pb::CLEAR_FORMULA);
    for b in &results {
        let Some(m) = b.profiles.get(primary) else { continue };
        let i = &b.info;
        let asc = if i.ascend.is_empty() || i.ascend == "None" { String::new() } else { format!("/{}", i.ascend) };
        let map = b.profiles.get("mapping").filter(|_| primary != "mapping").map(|x| format!(", mapa {}", num(x.dps))).unwrap_or_default();
        let resmark = if m.res.elemental_capped { "" } else { "!" };
        println!(
            "{:>2}. {:>5.1} {} | {}{} nv{} {} | DPS {} (acerto {} dot {}{}) | clear {} | EHP {} golpe-mín {} | vida {} ES {} | res {}/{}/{}/{}{} | mov {:+}% | {}",
            b.rank,
            match order { pb::Order::Forca => b.score.value, pb::Order::Clear => b.score.clear_pct, pb::Order::Ambos => b.score.both },
            b.label,
            i.class,
            asc,
            i.level,
            if i.skill.is_empty() { "sem skill" } else { &i.skill },
            num(m.dps),
            num(m.hit_dps),
            num(m.dot_dps),
            map,
            b.clear.as_ref().map(|c| format!("{:.1} mapas/h (abate {:.0}%, alvos {:.1}, {:.2} usos/s)", c.value, c.one_shot * 100.0, c.coverage, c.uses_per_s)).unwrap_or_else(|| "-".into()),
            num(m.ehp),
            num(m.min_max_hit),
            num(m.life),
            num(m.energy_shield),
            num(m.res.fire),
            num(m.res.cold),
            num(m.res.lightning),
            num(m.res.chaos),
            resmark,
            m.move_pct.round() as i64,
            if b.warnings.is_empty() { "ok".to_string() } else { format!("{} aviso(s)", b.warnings.len()) },
        );
    }
    for b in results.iter().filter(|b| !b.warnings.is_empty()) {
        println!("avisos {}: {}", b.label, b.warnings.join("; "));
    }
    for (s, e) in &errors {
        eprintln!("falhou: {s}: {e}");
    }
    Ok(())
}

/// `exc build otimizar`: roda o otimizador neste processo (é longo; o daemon atende pedidos curtos).
fn otimizar(p: &OptParams, json: bool) -> Result<()> {
    let pob = open()?;
    let quiet = json;
    let r = exc_pob::optimize::optimize(&pob, p, &mut |line: &str| {
        if !quiet {
            eprintln!("{line}");
        }
    })?;
    if json {
        println!("{}", serde_json::to_string(&r)?);
        return Ok(());
    }
    let b = &r.bench;
    println!(
        "{}/{} nv{} {} | objetivo {} = {} | {} avaliações (suportes {}, árvore {} em {} estados) | {:.1} ms/avaliação | {:.1}s{}",
        p.class,
        p.ascend,
        p.level,
        p.skill,
        p.objective.name(),
        num(r.value),
        r.support_evals + r.tree_evals,
        r.support_evals,
        r.tree_evals,
        r.tree_states,
        r.eval_ms,
        r.secs,
        if r.capped { " | limite de avaliações atingido" } else { "" }
    );
    if !r.gear.is_empty() {
        let g: Vec<String> = r.gear.iter().map(|(s, b)| format!("{s}={b}")).collect();
        println!("equipamento-modelo (v1, mods T2-T3, res no máximo): {}", g.join(", "));
    }
    let sup: Vec<&str> = r.supports.iter().map(|s| s.name.as_str()).collect();
    println!(
        "suportes: {}{}",
        if sup.is_empty() { "nenhum ganhou".to_string() } else { sup.join(", ") },
        if r.resupported { " (revistos depois da árvore)" } else { "" }
    );
    println!("árvore: {} de {} pontos, ascendência {}/{}; {} pedaços", r.points, r.points_budget, r.asc_points, exc_pob::optimize::ASC_POINTS, r.tree.len());
    let notable: Vec<String> = r.tree.iter().filter(|s| s.kind != "Normal").map(|s| format!("{}(+{})", s.name, s.cost)).collect();
    println!("notáveis/keystones: {}", notable.join(", "));
    for s in &r.swaps {
        println!("troca: -{} +{}", s.removed, s.added.join(", "));
    }
    let [a_str, a_dex, a_int] = r.attribute_nodes;
    let [g_str, g_dex, g_int] = r.gear_attribute;
    println!(
        "atributos: nós For {a_str} / Des {a_dex} / Int {a_int}{}{}",
        if g_str + g_dex + g_int > 0.0 { format!("; no equipamento +{} For +{} Des +{} Int", num(g_str), num(g_dex), num(g_int)) } else { String::new() },
        if r.reqs_ok { "" } else { "; REQUISITOS NÃO ATENDIDOS" }
    );
    println!(
        "DPS: início {} -> suportes {} -> árvore {} -> final {} | EHP {} | vida {} ES {}",
        num(r.start.dps),
        num(r.after_supports.dps),
        num(r.after_tree.dps),
        num(r.end.dps),
        num(r.end.ehp),
        num(r.end.life),
        num(r.end.es)
    );
    if let Some(m) = b.primary() {
        let c = b.clear.as_ref();
        println!(
            "bench: score {:.1} | DPS pinnacle {} | EHP {} golpe-mín {} | res {}/{}/{} | clear {}{}",
            b.score.value,
            num(m.dps),
            num(m.ehp),
            num(m.min_max_hit),
            num(m.res.fire),
            num(m.res.cold),
            num(m.res.lightning),
            c.map(|c| format!("{:.1} mapas/h (estimativa)", c.value)).unwrap_or_else(|| "-".into()),
            if r.meets { "" } else { " | ABAIXO DO MÍNIMO PEDIDO" }
        );
    }
    if !b.warnings.is_empty() {
        println!("avisos: {}", b.warnings.join("; "));
    }
    println!("código PoB: {}", r.code);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Lote: cada trabalhador é um processo `exc` com o próprio PoB (o PoB muda o diretório atual do
// processo e guarda estado global, então não divide processo).

/// Marca das linhas de resposta (o PoB pode imprimir outras coisas na saída).
const REPLY: &str = "@@";

/// Lado do processo filho: um pedido por linha, até a entrada fechar.
fn worker() -> Result<()> {
    use std::io::{BufRead, Write};
    let pob = open()?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let work: Work = serde_json::from_str(&line).context("pedido inválido")?;
        let reply = exc_pob::optimize::handle_work(&pob, &work);
        let mut out = std::io::stdout().lock();
        writeln!(out, "\n{REPLY}{reply}")?;
        out.flush()?;
    }
    Ok(())
}

struct Worker {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: std::io::BufReader<std::process::ChildStdout>,
}

impl Worker {
    fn spawn() -> Result<Worker> {
        use std::process::{Command, Stdio};
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args(["build", "otimizar-worker"]).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = cmd.spawn().context("iniciando trabalhador")?;
        let stdin = child.stdin.take().context("sem entrada")?;
        let stdout = std::io::BufReader::new(child.stdout.take().context("sem saída")?);
        Ok(Worker { child, stdin, stdout })
    }

    fn ask(&mut self, work: &Work) -> Result<Value> {
        use std::io::{BufRead, Write};
        writeln!(self.stdin, "{}", serde_json::to_string(work)?)?;
        self.stdin.flush()?;
        let mut line = String::new();
        loop {
            line.clear();
            if self.stdout.read_line(&mut line)? == 0 {
                bail!("o trabalhador encerrou");
            }
            if let Some(j) = line.strip_prefix(REPLY) {
                return Ok(serde_json::from_str(j)?);
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Distribui `jobs` entre os trabalhadores (cada um pede o próximo quando termina); um que cair é
/// reiniciado. `done` recebe (índice, resposta) na ordem em que ficam prontos.
fn parallel(workers: &mut [Option<Worker>], jobs: &[Work], mut done: impl FnMut(usize, Result<Value>) -> Result<()>) -> Result<()> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        for slot in workers.iter_mut() {
            let (tx, next) = (tx.clone(), &next);
            scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { break };
                    let reply = match slot.take().map_or_else(Worker::spawn, Ok) {
                        Ok(mut w) => {
                            let r = w.ask(job);
                            if r.is_ok() {
                                *slot = Some(w);
                            }
                            r
                        }
                        Err(e) => Err(e),
                    };
                    if tx.send((i, reply)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, r) in rx {
            done(i, r)?;
        }
        Ok(())
    })
}

/// Núcleos físicos (os lógicos de um mesmo núcleo não ajudam o LuaJIT o bastante para pagar a memória).
fn physical_cores() -> usize {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    #[cfg(windows)]
    {
        /// SYSTEM_LOGICAL_PROCESSOR_INFORMATION; `relationship` 0 = núcleo.
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Info {
            mask: usize,
            relationship: i32,
            data: [u64; 2],
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLogicalProcessorInformation(buffer: *mut Info, length: *mut u32) -> i32;
        }
        let size = std::mem::size_of::<Info>();
        let mut len = 0u32;
        // SAFETY: a primeira chamada só informa o tamanho; a segunda escreve no máximo `len` bytes no vetor.
        unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len) };
        let mut buf = vec![Info { mask: 0, relationship: -1, data: [0; 2] }; len as usize / size];
        if !buf.is_empty() && unsafe { GetLogicalProcessorInformation(buf.as_mut_ptr(), &mut len) } != 0 {
            let n = buf.iter().filter(|i| i.relationship == 0).count();
            if n > 0 {
                return n;
            }
        }
    }
    logical
}

struct Batch {
    params: OptParams,
    classes: Vec<String>,
    skills: Vec<String>,
    workers: Option<usize>,
    top: usize,
    codes: usize,
    out: Option<PathBuf>,
}

#[derive(serde::Deserialize)]
struct Listing {
    ascendancies: Vec<(String, String)>,
    skills: Vec<String>,
}

fn duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    match s {
        0..=119 => format!("{s}s"),
        120..=7199 => format!("{}min{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}min", s / 3600, s % 3600 / 60),
    }
}

fn read_records(file: &Path) -> Result<BTreeMap<String, Record>> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e).with_context(|| format!("lendo {}", file.display())),
    };
    // Uma linha cortada (execução interrompida) é ignorada; a mais recente de cada chave vale.
    Ok(text.lines().filter_map(|l| serde_json::from_str::<Record>(l).ok()).map(|r| (r.key.clone(), r)).collect())
}

/// `exc build otimizar-tudo`: todas as habilidades com dano x todas as ascendências, com retomada.
fn otimizar_tudo(b: Batch, json: bool) -> Result<()> {
    use std::io::Write;
    let t0 = std::time::Instant::now();
    let dir = install::installed_dir().context("PoB não instalado; rode `exc build setup`")?;
    let tag = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let out = b.out.clone().unwrap_or_else(|| install::data_root().join("otimizar").join("resultados.jsonl"));
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let n_workers = b.workers.unwrap_or_else(|| physical_cores().saturating_sub(2)).max(1);
    let mut workers: Vec<Option<Worker>> = (0..n_workers).map(|_| None).collect();

    // Ascendências e habilidades vêm dos dados do PoB.
    let mut first = Worker::spawn()?;
    let v = first.ask(&Work::List)?;
    if let Some(e) = v.get("error").and_then(Value::as_str) {
        bail!("listando habilidades: {e}");
    }
    let list: Listing = serde_json::from_value(v)?;
    workers[0] = Some(first);
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b);
    for c in &b.classes {
        if !list.ascendancies.iter().any(|(cl, a)| same(c, cl) || same(c, a)) {
            let all: Vec<String> = list.ascendancies.iter().map(|(c, a)| format!("{c}/{a}")).collect();
            bail!("classe ou ascendência desconhecida: {c} (existem {})", all.join(", "));
        }
    }
    for s in &b.skills {
        if !list.skills.iter().any(|n| same(s, n)) {
            bail!("habilidade desconhecida: {s} (nome da gema em inglês)");
        }
    }
    let ascends: Vec<&(String, String)> = list.ascendancies.iter().filter(|(cl, a)| b.classes.is_empty() || b.classes.iter().any(|c| same(c, cl) || same(c, a))).collect();
    let wanted: Vec<&String> = list.skills.iter().filter(|n| b.skills.is_empty() || b.skills.iter().any(|s| same(s, n))).collect();

    // Triagem: só habilidades que causam dano calculável com o equipamento-modelo.
    if !json {
        eprintln!("{} ascendências, {} gemas de habilidade; {n_workers} processos; triando o dano...", ascends.len(), wanted.len());
    }
    let probes: Vec<Work> = wanted.iter().map(|s| Work::Probe { skill: (*s).clone(), level: b.params.level }).collect();
    let mut damaging = vec![false; wanted.len()];
    parallel(&mut workers, &probes, |i, r| {
        match r {
            Ok(v) => damaging[i] = v["dps"].as_f64().unwrap_or(0.0) > 0.0,
            Err(e) => eprintln!("triagem de {}: {e:#}", wanted[i]),
        }
        Ok(())
    })?;
    let skills: Vec<&String> = wanted.iter().zip(&damaging).filter(|(_, d)| **d).map(|(s, _)| *s).collect();
    if skills.is_empty() {
        bail!("nenhuma habilidade com dano calculável no filtro pedido");
    }
    let probe_secs = t0.elapsed().as_secs_f64();

    let mut records = read_records(&out)?;
    let mut keys = Vec::new();
    let mut jobs = Vec::new();
    let mut params = Vec::new();
    for skill in &skills {
        for (class, ascend) in ascends.iter().map(|a| (&a.0, &a.1)) {
            let p = OptParams { class: class.clone(), ascend: ascend.clone(), skill: (*skill).clone(), ..b.params.clone() };
            let key = p.key(&tag);
            keys.push(key.clone());
            // Erros são tentados de novo.
            if records.get(&key).is_none_or(|r| r.status == "erro") {
                jobs.push(Work::Opt { key: key.clone(), params: Box::new(p.clone()) });
                params.push((key, p));
            }
        }
    }
    let resumed = keys.len() - jobs.len();
    if !json {
        eprintln!(
            "{} habilidades com dano ({} sem) x {} ascendências = {} combinações; {resumed} já prontas em {}; triagem {}",
            skills.len(),
            wanted.len() - skills.len(),
            ascends.len(),
            keys.len(),
            out.display(),
            duration(probe_secs)
        );
    }

    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&out).with_context(|| format!("abrindo {}", out.display()))?;
    // Fecha uma linha que uma execução interrompida tenha deixado pela metade.
    if std::fs::read(&out).is_ok_and(|b| !b.is_empty() && !b.ends_with(b"\n")) {
        writeln!(file)?;
    }
    let run = std::time::Instant::now();
    let mut last = std::time::Instant::now();
    let (mut done, mut secs, mut evals) = (0usize, 0.0f64, 0usize);
    parallel(&mut workers, &jobs, |i, r| {
        let (key, p) = &params[i];
        let rec = r
            .and_then(|v| serde_json::from_value::<Record>(v).context("resposta inesperada"))
            .unwrap_or_else(|e| Record::failed(key, p, format!("{e:#}")));
        writeln!(file, "{}", serde_json::to_string(&rec)?)?;
        file.flush()?;
        done += 1;
        secs += rec.secs;
        evals += rec.evals;
        if !json && (done <= 3 || done == jobs.len() || last.elapsed().as_secs() >= 20) {
            last = std::time::Instant::now();
            let eta = run.elapsed().as_secs_f64() / done as f64 * (jobs.len() - done) as f64;
            eprintln!(
                "[{done}/{}] {}/{} {}: {} {:.0}s | decorrido {} | falta ~{}",
                jobs.len(),
                rec.class,
                rec.ascend,
                rec.skill,
                if rec.status == "erro" { rec.error.clone().unwrap_or_default() } else { format!("DPS {}", num(rec.dps)) },
                rec.secs,
                duration(run.elapsed().as_secs_f64()),
                duration(eta)
            );
        }
        records.insert(rec.key.clone(), rec);
        Ok(())
    })?;
    drop(workers);
    let run_secs = run.elapsed().as_secs_f64();

    let found: Vec<Record> = keys.iter().filter_map(|k| records.get(k).cloned()).collect();
    let ranked = exc_pob::optimize::rank_records(&found, b.params.objective);
    let errors = found.iter().filter(|r| r.status == "erro").count();
    let no_damage = found.iter().filter(|r| r.status == "sem_dano").count();
    // Projeção para todas as ascendências e habilidades com dano, no mesmo modo.
    let mean = {
        let ok: Vec<f64> = found.iter().filter(|r| r.status != "erro").map(|r| r.secs).collect();
        if ok.is_empty() { 0.0 } else { ok.iter().sum::<f64>() / ok.len() as f64 }
    };
    let total_skills = if b.skills.is_empty() { Some(skills.len()) } else { None };
    let projection = total_skills.map(|s| {
        let combos = s * list.ascendancies.len();
        (combos, combos as f64 * mean / n_workers as f64)
    });
    let rate = if secs > 0.0 { evals as f64 / secs } else { 0.0 };

    if json {
        let top: Vec<Value> = ranked.iter().take(b.top).map(|(v, i)| json!({"value": v, "result": found[*i]})).collect();
        println!(
            "{}",
            json!({"objective": b.params.objective.name(), "combinations": keys.len(), "resumed": resumed, "ran": done, "errors": errors, "no_damage": no_damage,
                "workers": n_workers, "wall_secs": t0.elapsed().as_secs_f64(), "run_secs": run_secs, "evals_per_s_per_worker": rate, "mean_job_secs": mean,
                "projection": projection.map(|(c, s)| json!({"combinations": c, "secs": s})), "file": out, "top": top})
        );
        return Ok(());
    }
    println!(
        "{} combinações ({done} calculadas agora, {resumed} reaproveitadas, {errors} erro(s), {no_damage} sem dano) | {n_workers} processos | total {} (cálculo {}) | {:.0} avaliações/s por processo | {:.1}s por combinação",
        keys.len(),
        duration(t0.elapsed().as_secs_f64()),
        duration(run_secs),
        rate,
        mean
    );
    if let Some((combos, s)) = projection {
        println!("projeção para tudo ({} ascendências x {} habilidades = {combos}): {}", list.ascendancies.len(), skills.len(), duration(s));
    }
    println!("ranking por {} (equipamento-modelo; valores do bench):", b.params.objective.name());
    println!(" #     nota  ascendência | habilidade | DPS | EHP | golpe-mín | mapas/h");
    for (n, (v, i)) in ranked.iter().take(b.top).enumerate() {
        let r = &found[*i];
        let mark = match (r.meets, r.reqs_ok) {
            (true, true) => "",
            (false, _) => " | abaixo do mínimo",
            (_, false) => " | falta atributo",
        };
        println!(
            "{:>2} {:>8}  {}/{} | {} | {} | {} | {} | {:.1}{mark}",
            n + 1,
            num(*v),
            r.class,
            r.ascend,
            r.skill,
            num(r.dps),
            num(r.ehp),
            num(r.maxhit),
            r.clear
        );
    }
    for (n, (_, i)) in ranked.iter().take(b.codes.min(b.top)).enumerate() {
        let r = &found[*i];
        println!("código #{} ({} {}; suportes: {}): {}", n + 1, r.ascend, r.skill, r.supports.join(", "), r.code);
    }
    for r in found.iter().filter(|r| r.status == "erro").take(5) {
        eprintln!("erro: {}/{} {}: {}", r.class, r.ascend, r.skill, r.error.as_deref().unwrap_or(""));
    }
    println!("resultados: {}", out.display());
    Ok(())
}

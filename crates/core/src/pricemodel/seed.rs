//! Coleta de dados em segundo plano para o modelo de preço (opt-in).
//!
//! - **Orçamento** (`SeedState`, em `cache\seed_state.json`, compartilhado entre processos): no
//!   máximo 2 buscas por minuto e 150 por 6 h, e nunca com o estado do servidor acima de 50% de
//!   qualquer regra (`trade::rate_load`).
//! - **Alvos** (`rank`): cada combinação (classe, base, filtro de mods) recebe uma pontuação
//!   recalculada a cada ciclo: demanda real do usuário (histórico e cache do trade, com peso por
//!   recência), plano da build, carência do modelo (poucos dados ou backtest ruim), prior de valor
//!   (poe.ninja e medianas guardadas), pesos curados em `demand.json` e, para os filtros de mods,
//!   os stats mais vistos nos itens do usuário e de maior peso aprendido. Sem nenhuma demanda
//!   ainda (nem plano, nem `demand.json`), vale a rotação fixa.
//! - **Execução** (`run_step`): uma busca (10 anúncios) por passo, em faixas de preço variadas
//!   (barato e caro), deslocamentos diferentes e ~20% das buscas por sussurro (`online`) para o
//!   modelo aprender a diferença para a compra instantânea (`securable`); os anúncios entram no
//!   armazém pelo `sink`.
//!
//! # `demand.json` (opcional, curado à mão)
//!
//! `%LOCALAPPDATA%\ExileCodex\demand.json`, para refletir popularidade e força das builds sem
//! chamar APIs protegidas do poe.ninja. Todos os campos são opcionais; pesos são relativos
//! (o maior vira 1,0):
//!
//! ```json
//! {"updated": "2026-12-21",
//!  "bases":   {"Ruby Ring": 3, "Vile Robe": 1},
//!  "uniques": {"Headhunter": 2},
//!  "stats":   {"explicit.stat_3299347043": 2},
//!  "classes": {"accessory.ring": 5, "armour.boots": 1}}
//! ```
//!
//! `bases` e `uniques` (o nome em inglês; a base do único vem do poe.ninja) viram demanda por
//! base e por classe; `stats` reforça filtros de mods com esse id; `classes` pesa a classe toda.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::data::{app_dir, cache_dir};
use super::{ClassStat, Gate, PriceStore, query_for};
use crate::advisor::BuildPlan;
use crate::economy::PriceCache;
use crate::item::{self, Lang, ModKind, Rarity};
use crate::names::NameMap;
use crate::trade::{self, StatDb, TradeClient};

pub const MAX_PER_MIN: usize = 2;
pub const MAX_PER_6H: usize = 150;
/// Para de coletar se qualquer regra do servidor passar desta fração.
pub const MAX_LOAD: f64 = 0.5;
/// Depois de um F2, a coleta espera este tempo.
pub const F2_PAUSE_SECS: u64 = 120;
const SIX_H: u64 = 6 * 3600;
/// Meia-vida da contagem de execuções de um alvo (rodízio) e da demanda do usuário.
const RUN_HALF_LIFE_S: f64 = SIX_H as f64;
const DEMAND_HALF_LIFE_DAYS: f64 = 7.0;

/// Pesos da pontuação de um alvo (a demanda real do usuário é o maior).
const W_DEMAND: f64 = 0.35;
const W_PLAN: f64 = 0.20;
const W_NEED: f64 = 0.25;
const W_VALUE: f64 = 0.10;
const W_CURATED: f64 = 0.10;
const W_FLOOR: f64 = 0.05;

/// Classes (categorias do trade) cobertas, na ordem da rotação fixa.
pub const FIXED_CLASSES: &[&str] = &[
    "accessory.ring",
    "accessory.amulet",
    "accessory.belt",
    "armour.boots",
    "armour.gloves",
    "armour.helmet",
    "armour.chest",
    "armour.shield",
    "armour.focus",
    "armour.quiver",
    "weapon.bow",
    "weapon.crossbow",
    "weapon.warstaff",
    "weapon.wand",
    "weapon.staff",
    "weapon.sceptre",
    "weapon.twomace",
];

// ---------------------------------------------------------------------------------------
// Orçamento persistido
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RunRec {
    /// Execuções recentes (decai pela metade a cada 6 h).
    pub c: f32,
    pub ts: u64,
    /// Execuções no total (escolhe a faixa de preço e o deslocamento).
    pub n: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SeedState {
    /// Instantes (s) das buscas de coleta nas últimas 6 h.
    pub stamps: Vec<u64>,
    /// Anúncios baixados desde sempre.
    pub collected: u64,
    pub searches: u64,
    pub runs: BTreeMap<String, RunRec>,
    /// Últimas buscas (classe, veio da rotação fixa): base da diversidade do ciclo.
    #[serde(default)]
    pub recent: Vec<(String, bool)>,
}

impl SeedState {
    pub fn path() -> PathBuf {
        cache_dir().join("seed_state.json")
    }

    pub fn load() -> SeedState {
        std::fs::read(Self::path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(b) = serde_json::to_vec(self) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }

    /// Buscas dentro da janela (s) que termina em `now`.
    pub fn used_in(&self, window: u64, now: u64) -> usize {
        self.stamps.iter().filter(|&&t| now < t + window).count()
    }

    /// Segundos até poder buscar de novo dentro do orçamento (0 = já pode).
    pub fn wait_for(&self, now: u64) -> u64 {
        let mut wait = 0;
        for (window, max) in [(60u64, MAX_PER_MIN), (SIX_H, MAX_PER_6H)] {
            let mut inside: Vec<u64> = self.stamps.iter().copied().filter(|&t| now < t + window).collect();
            if inside.len() >= max {
                inside.sort_unstable();
                // O mais antigo que ainda conta precisa sair da janela.
                let oldest = inside[inside.len() - max];
                wait = wait.max(oldest + window - now);
            }
        }
        wait
    }

    /// Registra uma busca (antes de fazê-la: falha também gasta orçamento).
    pub fn record_search(&mut self, now: u64) {
        self.stamps.retain(|&t| now < t + SIX_H);
        self.stamps.push(now);
        self.searches += 1;
    }

    pub fn runs_of(&self, key: &str, now: u64) -> f64 {
        self.runs.get(key).map_or(0.0, |r| r.c as f64 * 0.5f64.powf(now.saturating_sub(r.ts) as f64 / RUN_HALF_LIFE_S))
    }

    pub fn total_runs_of(&self, key: &str) -> u32 {
        self.runs.get(key).map_or(0, |r| r.n)
    }

    pub fn bump(&mut self, key: &str, now: u64, by: f32) {
        let cur = self.runs_of(key, now) as f32;
        let n = self.total_runs_of(key);
        self.runs.insert(key.to_string(), RunRec { c: cur + by, ts: now, n: n + 1 });
        // Poda alvos esquecidos.
        if self.runs.len() > 600 {
            self.runs.retain(|_, r| now.saturating_sub(r.ts) < 7 * 86_400);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Alvos
// ---------------------------------------------------------------------------------------

/// Filtro de mods de uma busca: todos os stats (`count_min == 0`) ou pelo menos `count_min` deles.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Template {
    pub label: String,
    /// (`explicit.stat_N`, mínimo)
    pub filters: Vec<(String, f64)>,
    pub count_min: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Parts {
    /// Demanda real do usuário (histórico e buscas recentes), 0..1.
    pub demand: f64,
    pub plan: f64,
    /// Carência do modelo (poucos dados / backtest ruim), 0..1.
    pub need: f64,
    /// Prior de valor (preços do poe.ninja e medianas), 0..1.
    pub value: f64,
    /// Pesos de `demand.json`, 0..1.
    pub curated: f64,
    /// Fator do filtro de mods (0,5–1).
    pub tmpl: f64,
    /// Rotação fixa (ainda sem histórico, plano nem pesos curados).
    pub fallback: bool,
}

#[derive(Debug, Clone)]
pub struct Target {
    pub key: String,
    pub class: String,
    pub base: Option<String>,
    pub template: Option<Template>,
    pub score: f64,
    /// `score` dividido pelas execuções recentes: o que ordena.
    pub effective: f64,
    pub parts: Parts,
}

impl Target {
    pub fn label(&self) -> String {
        let mut s = self.class.clone();
        if let Some(b) = &self.base {
            s.push_str(&format!(" [{b}]"));
        }
        if let Some(t) = &self.template {
            s.push_str(&format!(" + {}", t.label));
        }
        s
    }
}

/// Um item que o usuário consultou.
#[derive(Debug, Clone)]
pub struct Demand {
    pub w: f64,
    pub class: String,
    pub base: Option<String>,
    pub stats: Vec<String>,
}

/// Base (ou único) do plano da build com classe conhecida.
#[derive(Debug, Clone)]
pub struct PlanHit {
    pub class: String,
    pub base: String,
    pub w: f64,
}

#[derive(Debug, Clone, Default)]
pub struct ClassInfo {
    pub class: String,
    pub records: usize,
    pub median_ex: f64,
    /// Preço típico (ex) das bases/únicos desta classe no poe.ninja.
    pub cache_ex: f64,
    /// Fração <2x do último backtest, se a classe já foi avaliada.
    pub within_2x: Option<f32>,
    pub stats: Vec<ClassStat>,
}

/// Pesos de `demand.json` já resolvidos e normalizados (0..1).
#[derive(Debug, Clone, Default)]
pub struct Curated {
    pub classes: HashMap<String, f64>,
    /// (classe, base)
    pub bases: HashMap<(String, String), f64>,
    pub stats: HashMap<String, f64>,
}

impl Curated {
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty() && self.bases.is_empty() && self.stats.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Inputs {
    pub demand: Vec<Demand>,
    pub plan: Vec<PlanHit>,
    pub classes: Vec<ClassInfo>,
    pub curated: Curated,
    /// base em minúsculas -> preço (ex) no poe.ninja
    pub base_ex: HashMap<String, f64>,
    /// Filtros fixos por classe (ids já resolvidos).
    pub fixed: HashMap<String, Vec<Template>>,
}

fn norm(x: f64, max: f64) -> f64 {
    if max > 0.0 { (x / max).clamp(0.0, 1.0) } else { 0.0 }
}

fn value_score(ex: f64) -> f64 {
    ((1.0 + ex.max(0.0)).ln() / 301f64.ln()).clamp(0.0, 1.0)
}

fn need_score(records: usize, within_2x: Option<f32>) -> f64 {
    let few = 1.0 - (records as f64 / 500.0).min(1.0);
    let acc = match within_2x {
        Some(w) => (1.0 - w as f64 / 0.8).clamp(0.0, 1.0),
        None => 1.0,
    };
    0.6 * few + 0.4 * acc
}

/// Pontuação de todos os alvos, do mais prioritário para o menos.
pub fn rank(inp: &Inputs, st: &SeedState, now: u64) -> Vec<Target> {
    let fallback = inp.demand.is_empty() && inp.plan.is_empty() && inp.curated.is_empty();
    let mut classes: Vec<String> = FIXED_CLASSES.iter().map(|c| c.to_string()).collect();
    for c in inp.classes.iter().map(|c| &c.class).chain(inp.demand.iter().map(|d| &d.class)).chain(inp.plan.iter().map(|p| &p.class)).chain(inp.curated.classes.keys()) {
        if !classes.contains(c) {
            classes.push(c.clone());
        }
    }
    let info: HashMap<&str, &ClassInfo> = inp.classes.iter().map(|c| (c.class.as_str(), c)).collect();

    let mut dem_class: HashMap<&str, f64> = HashMap::new();
    let mut dem_base: HashMap<(&str, &str), f64> = HashMap::new();
    let mut dem_stat: HashMap<(&str, &str), f64> = HashMap::new();
    for d in &inp.demand {
        *dem_class.entry(&d.class).or_default() += d.w;
        if let Some(b) = &d.base {
            *dem_base.entry((&d.class, b)).or_default() += d.w;
        }
        for s in &d.stats {
            *dem_stat.entry((&d.class, s)).or_default() += d.w;
        }
    }
    let max_dc = dem_class.values().cloned().fold(0.0, f64::max);
    let max_db = dem_base.values().cloned().fold(0.0, f64::max);
    let mut plan_class: HashMap<&str, f64> = HashMap::new();
    let mut plan_base: HashMap<(&str, &str), f64> = HashMap::new();
    for p in &inp.plan {
        let e = plan_class.entry(&p.class).or_default();
        *e = e.max(p.w);
        let e = plan_base.entry((&p.class, &p.base)).or_default();
        *e = e.max(p.w);
    }
    let cur_base = |c: &str, b: &str| inp.curated.bases.get(&(c.to_string(), b.to_string())).copied().unwrap_or(0.0);

    let mut out: Vec<Target> = Vec::new();
    let mut idx = 0usize;
    for class in &classes {
        let ci = info.get(class.as_str());
        let need = need_score(ci.map_or(0, |c| c.records), ci.and_then(|c| c.within_2x));
        let v_class = ci.map_or(0.0, |c| value_score(c.median_ex.max(c.cache_ex)));
        let demand = norm(dem_class.get(class.as_str()).copied().unwrap_or(0.0), max_dc);
        let plan = plan_class.get(class.as_str()).copied().unwrap_or(0.0);
        let curated = inp.curated.classes.get(class).copied().unwrap_or(0.0);

        // Filtros de mods: stats do usuário nesta classe x peso aprendido x pesos curados; mais os fixos.
        let max_ds = dem_stat.iter().filter(|((c, _), _)| *c == class.as_str()).map(|(_, v)| *v).fold(0.0, f64::max);
        let learned: Vec<&ClassStat> = ci.map(|c| c.stats.iter().filter(|s| s.n >= 8 && s.id.starts_with("explicit.")).collect()).unwrap_or_default();
        let max_w = learned.iter().map(|s| s.weight as f64).fold(0.0, f64::max);
        let mut cands: Vec<(Template, f64)> = Vec::new();
        let mut ids: Vec<&str> = dem_stat.keys().filter(|(c, _)| *c == class.as_str()).map(|(_, s)| *s).filter(|s| s.starts_with("explicit.")).collect();
        for s in &learned {
            if !ids.contains(&s.id.as_str()) {
                ids.push(&s.id);
            }
        }
        ids.sort_unstable();
        for id in ids {
            let freq = norm(dem_stat.get(&(class.as_str(), id)).copied().unwrap_or(0.0), max_ds);
            let ls = learned.iter().find(|s| s.id == id);
            let w = ls.map_or(0.0, |s| norm(s.weight as f64, max_w));
            let cs = inp.curated.stats.get(id).copied().unwrap_or(0.0);
            let min = ls.map_or(1.0, |s| (0.8 * s.median as f64).floor().max(1.0));
            cands.push((Template { label: id.to_string(), filters: vec![(id.to_string(), min)], count_min: 0 }, 0.5 * freq + 0.4 * w + 0.1 * cs));
        }
        for t in inp.fixed.get(class.as_str()).into_iter().flatten() {
            if !cands.iter().any(|(c, _)| c.filters == t.filters) {
                cands.push((t.clone(), 0.2));
            }
        }
        cands.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.label.cmp(&b.0.label)));
        cands.truncate(3);

        let mk = |base: Option<&str>, tmpl: Option<&Template>, parts: Parts, idx: &mut usize| -> Target {
            let key = format!("{class}|{}|{}", base.unwrap_or(""), tmpl.map_or("", |t| t.label.as_str()));
            let s = if parts.fallback {
                1.0 - *idx as f64 * 1e-4
            } else {
                (W_DEMAND * parts.demand + W_PLAN * parts.plan + W_NEED * parts.need + W_VALUE * parts.value + W_CURATED * parts.curated + W_FLOOR) * parts.tmpl
            };
            *idx += 1;
            Target {
                // Rodízio: cada execução do alvo (e, mais leve, da classe) baixa a vez dele.
                effective: s / (1.0 + st.runs_of(&key, now)) / (1.0 + 0.3 * st.runs_of(&class_key(class), now)),
                key,
                class: class.clone(),
                base: base.map(str::to_string),
                template: tmpl.cloned(),
                score: s,
                parts,
            }
        };
        let cls_parts = |tmpl: f64| Parts { demand, plan, need, value: v_class, curated, tmpl, fallback };
        out.push(mk(None, None, cls_parts(0.6), &mut idx));
        for (t, tv) in &cands {
            out.push(mk(None, Some(t), cls_parts(0.5 + 0.5 * tv), &mut idx));
        }

        // Bases com demanda, no plano ou curadas: um alvo com a base, sem filtro e com o melhor filtro.
        let mut bases: Vec<(&str, f64, f64, f64)> = Vec::new();
        for (&(c, b), &v) in &dem_base {
            if c == class.as_str() {
                bases.push((b, norm(v, max_db), plan_base.get(&(c, b)).copied().unwrap_or(0.0), cur_base(c, b)));
            }
        }
        for (&(c, b), &p) in &plan_base {
            if c == class.as_str() && !bases.iter().any(|x| x.0 == b) {
                bases.push((b, 0.0, p, cur_base(c, b)));
            }
        }
        for ((c, b), &w) in &inp.curated.bases {
            if c == class && !bases.iter().any(|x| x.0 == b) {
                bases.push((b, 0.0, 0.0, w));
            }
        }
        let pri = |x: &(&str, f64, f64, f64)| W_DEMAND * x.1 + W_PLAN * x.2 + W_CURATED * x.3;
        bases.sort_by(|a, b| pri(b).total_cmp(&pri(a)).then(a.0.cmp(b.0)));
        for (b, d, p, cu) in bases.into_iter().take(2) {
            let v = inp.base_ex.get(&b.to_lowercase()).map_or(v_class, |&ex| value_score(ex));
            let parts = |tmpl: f64| Parts { demand: d, plan: p, need, value: v, curated: cu, tmpl, fallback: false };
            out.push(mk(Some(b), None, parts(0.6), &mut idx));
            if let Some((t, tv)) = cands.first() {
                out.push(mk(Some(b), Some(t), parts(0.5 + 0.5 * tv), &mut idx));
            }
        }
    }
    out.sort_by(|a, b| b.effective.total_cmp(&a.effective).then(a.key.cmp(&b.key)));
    out
}

// ---------------------------------------------------------------------------------------
// Diversidade do ciclo
// ---------------------------------------------------------------------------------------

/// Buscas consideradas um ciclo.
pub const CYCLE: usize = 10;
/// Fatia máxima de um ciclo para a classe do alvo principal.
pub const MAX_TOP_SHARE: f64 = 0.4;
/// Fatia mínima do ciclo para a rotação fixa de classes comuns.
pub const MIN_FALLBACK_SHARE: f64 = 0.3;
/// A rotação fixa continua até cada classe comum ter este tanto de registros.
pub const FALLBACK_MIN_RECORDS: usize = 300;

/// Escolhe o alvo da próxima busca impondo diversidade: no máximo 40% do ciclo na classe mais
/// pedida, pelo menos 30% na rotação fixa enquanto alguma classe comum tiver menos de 300
/// registros, e rodízio entre as classes distintas dos primeiros alvos. `ranked` vem ordenado;
/// `records` = registros por classe. Devolve o alvo e se veio da rotação fixa.
pub fn pick_diverse<'a>(ranked: &'a [Target], records: &HashMap<String, usize>, recent: &[(String, bool)]) -> Option<(&'a Target, bool)> {
    let first = ranked.first()?;
    let win = &recent[recent.len().saturating_sub(CYCLE - 1)..];
    let n = win.len() + 1;
    let count = |c: &str| win.iter().filter(|(k, _)| k == c).count();
    let last_seen = |c: &str| win.iter().rposition(|(k, _)| k == c).map_or(0, |i| i + 1);
    let fb_count = win.iter().filter(|(_, f)| *f).count();
    let recs = |c: &str| records.get(c).copied().unwrap_or(0);
    let best_of = |c: &str| ranked.iter().find(|t| t.class == c);

    // 1) Rotação fixa: classe comum ainda rala, a menos recente (depois a de menos registros).
    let thin: Vec<&str> = FIXED_CLASSES.iter().copied().filter(|c| recs(c) < FALLBACK_MIN_RECORDS && best_of(c).is_some()).collect();
    if !thin.is_empty() && (fb_count as f64) < MIN_FALLBACK_SHARE * n as f64 {
        let c = thin.iter().copied().min_by_key(|c| (last_seen(c), recs(c))).unwrap();
        return best_of(c).map(|t| (t, true));
    }

    // 2) Alvos principais: rodízio entre as classes distintas do topo, respeitando o teto de 40%.
    let cap = (MAX_TOP_SHARE * n as f64).ceil() as usize;
    let mut classes: Vec<&str> = Vec::new();
    for t in ranked {
        if !classes.contains(&t.class.as_str()) {
            classes.push(&t.class);
        }
        if classes.len() >= CYCLE {
            break;
        }
    }
    let pick = classes
        .iter()
        .enumerate()
        .filter(|(_, c)| count(c) < cap)
        .min_by_key(|(i, c)| (count(c), *i))
        .map(|(_, c)| *c)
        .or_else(|| classes.iter().copied().min_by_key(|c| count(c)));
    pick.and_then(best_of).or(Some(first)).map(|t| (t, false))
}

// ---------------------------------------------------------------------------------------
// Consulta de coleta
// ---------------------------------------------------------------------------------------

/// Faixas de preço percorridas por alvo: (mínimo, moeda, ordem). Cobrem do barato ao caro.
const BANDS: &[(f64, &str, &str)] = &[
    (2.0, "exalted", "asc"),
    (10.0, "exalted", "asc"),
    (50.0, "exalted", "asc"),
    (0.0, "", "asc"),
    (1.0, "divine", "asc"),
    (5.0, "divine", "asc"),
    (0.0, "", "desc"),
];

/// Chave do contador de execuções da classe toda.
pub fn class_key(class: &str) -> String {
    format!("class|{class}")
}

/// Estado da busca: compra instantânea na maioria, sussurro em 1 de cada 5.
pub fn status_for(runs: u32) -> &'static str {
    if runs % 5 == 4 { "online" } else { "securable" }
}

/// (consulta do trade, deslocamento dentro dos resultados, descrição da faixa)
pub fn build_query(t: &Target, runs: u32) -> (Value, usize, String) {
    let (min, cur, sort) = BANDS[runs as usize % BANDS.len()];
    let skip = (runs as usize / BANDS.len() % 3) * 10;
    let status = status_for(runs);
    let mut q = serde_json::Map::new();
    q.insert("status".into(), json!({ "option": status }));
    if let Some(b) = &t.base {
        q.insert("type".into(), json!(b));
    }
    if let Some(tp) = &t.template {
        let f: Vec<Value> = tp.filters.iter().map(|(id, m)| json!({ "id": id, "value": { "min": m }, "disabled": false })).collect();
        let g = if tp.count_min > 0 { json!({ "type": "count", "value": { "min": tp.count_min }, "filters": f }) } else { json!({ "type": "and", "filters": f }) };
        q.insert("stats".into(), json!([g]));
    }
    let mut tf = serde_json::Map::new();
    if t.base.is_none() {
        tf.insert("category".into(), json!({ "option": t.class }));
    }
    tf.insert("rarity".into(), json!({ "option": "rare" }));
    let mut filters = serde_json::Map::new();
    filters.insert("type_filters".into(), json!({ "filters": Value::Object(tf) }));
    if min > 0.0 {
        filters.insert("trade_filters".into(), json!({ "filters": { "price": { "option": cur, "min": min } } }));
    }
    filters.insert("misc_filters".into(), json!({ "filters": { "corrupted": { "option": "false" } } }));
    q.insert("filters".into(), Value::Object(filters));
    let desc = if min > 0.0 { format!("a partir de {min} {cur}") } else { "sem mínimo".into() };
    let desc = format!("{status}, {desc}, {sort}, desloc. {skip}");
    (json!({ "query": Value::Object(q), "sort": { "price": sort } }), skip, desc)
}

// ---------------------------------------------------------------------------------------
// Entradas reais (histórico, plano, pesos curados, caches)
// ---------------------------------------------------------------------------------------

/// Tudo o que `rank` precisa, lido do disco e do armazém.
pub struct Env {
    pub store: PriceStore,
    pub league: String,
    pub en: StatDb,
    pub pt: Option<StatDb>,
    pub plan_path: Option<PathBuf>,
    /// Restringe os alvos a uma classe (`exc model seed --classe`).
    pub only_class: Option<String>,
}

pub fn history_path() -> PathBuf {
    app_dir().join("history.json")
}

pub fn default_plan_path() -> PathBuf {
    app_dir().join("plan.json")
}

pub fn demand_path() -> PathBuf {
    app_dir().join("demand.json")
}

fn decay(age_s: u64) -> f64 {
    0.5f64.powf(age_s as f64 / 86_400.0 / DEMAND_HALF_LIFE_DAYS)
}

/// Pesos de `demand.json` resolvidos para (classe, base) com o índice base -> classe do armazém.
/// `uniques`: nome -> base do único (poe.ninja).
pub fn resolve_curated(doc: &Value, by_base: &HashMap<String, (String, String)>, unique_base: &dyn Fn(&str) -> Option<String>) -> Curated {
    let obj = |k: &str| doc.get(k).and_then(Value::as_object);
    let mut raw_bases: HashMap<(String, String), f64> = HashMap::new();
    let mut add_base = |b: &str, w: f64| {
        if let Some((base, class)) = by_base.get(&b.to_lowercase()) {
            let e = raw_bases.entry((class.clone(), base.clone())).or_default();
            *e = e.max(w);
        }
    };
    for (b, w) in obj("bases").into_iter().flatten() {
        add_base(b, w.as_f64().unwrap_or(0.0));
    }
    for (u, w) in obj("uniques").into_iter().flatten() {
        if let Some(b) = unique_base(u) {
            add_base(&b, w.as_f64().unwrap_or(0.0));
        }
    }
    let mut raw_classes: HashMap<String, f64> = HashMap::new();
    for ((c, _), w) in &raw_bases {
        let e = raw_classes.entry(c.clone()).or_default();
        *e = e.max(*w);
    }
    for (c, w) in obj("classes").into_iter().flatten() {
        let e = raw_classes.entry(c.clone()).or_default();
        *e = e.max(w.as_f64().unwrap_or(0.0));
    }
    let raw_stats: HashMap<String, f64> = obj("stats").into_iter().flatten().map(|(k, w)| (k.clone(), w.as_f64().unwrap_or(0.0))).collect();
    let max = raw_bases.values().chain(raw_classes.values()).chain(raw_stats.values()).cloned().fold(0.0, f64::max);
    let n = |m: HashMap<String, f64>| -> HashMap<String, f64> { m.into_iter().map(|(k, v)| (k, norm(v, max))).filter(|(_, v)| *v > 0.0).collect() };
    Curated {
        classes: n(raw_classes),
        bases: raw_bases.into_iter().map(|(k, v)| (k, norm(v, max))).filter(|(_, v)| *v > 0.0).collect(),
        stats: n(raw_stats),
    }
}

impl Env {
    pub fn new(store: PriceStore, league: &str, plan_path: Option<PathBuf>) -> Result<Env> {
        Ok(Env { store, league: league.to_string(), en: StatDb::load_or_fetch("en")?, pt: StatDb::load_or_fetch("pt").ok(), plan_path, only_class: None })
    }

    fn db_for(&self, lang: Lang) -> &StatDb {
        match (lang, &self.pt) {
            (Lang::PtBr, Some(p)) => p,
            _ => &self.en,
        }
    }

    /// Itens do histórico do overlay e consultas do cache do trade, com peso por recência.
    fn demand(&self, names: Option<&NameMap>, now: u64) -> Vec<Demand> {
        let mut out = Vec::new();
        if let Some(v) = std::fs::read(history_path()).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            for e in v.get("entries").and_then(Value::as_array).into_iter().flatten() {
                let (Some(text), ts) = (e.get("text").and_then(Value::as_str), e.get("ts").and_then(Value::as_u64).unwrap_or(0)) else { continue };
                let Ok(it) = item::parse(text) else { continue };
                if !matches!(it.rarity, Rarity::Rare | Rarity::Magic) {
                    continue;
                }
                let nm = if it.lang == Lang::PtBr { names } else { None };
                if let Some(q) = query_for(&it, nm, self.db_for(it.lang)) {
                    out.push(Demand { w: decay(now.saturating_sub(ts)), class: q.class, base: q.base, stats: q.stats.into_iter().map(|s| s.0).collect() });
                }
            }
        }
        // Cache do trade: as buscas já feitas (peso menor; espelha parte do histórico).
        if let Some(Value::Array(v)) = std::fs::read(cache_dir().join("trade_results.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            for e in v {
                let ts = e.get("ts").and_then(Value::as_u64).unwrap_or(0);
                let Some(q) = e.pointer("/est/query/query") else { continue };
                let base = q.get("type").and_then(Value::as_str).map(str::to_string);
                let class = q
                    .pointer("/filters/type_filters/filters/category/option")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| base.as_deref().and_then(|b| self.store.class_of_base(b)));
                let Some(class) = class else { continue };
                let stats = q
                    .pointer("/stats/0/filters")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|f| f.get("id").and_then(Value::as_str).map(str::to_string)).collect())
                    .unwrap_or_default();
                out.push(Demand { w: 0.5 * decay(now.saturating_sub(ts)), class, base, stats });
            }
        }
        out
    }

    /// Reúne as entradas do `rank` neste instante (recalculado a cada ciclo).
    pub fn inputs(&self, now: u64) -> Inputs {
        let names = NameMap::load(&crate::names::default_names_path("pt")).ok();
        let cache = PriceCache::load(&crate::economy::default_cache_path()).ok();
        let gate = Gate::load(&self.league);
        let bases = self.store.bases();
        let by_base: HashMap<String, (String, String)> = bases.iter().map(|(b, c)| (b.to_lowercase(), (b.clone(), c.clone()))).collect();
        let en_name = |s: &str| names.as_ref().and_then(|m| m.to_en(s)).unwrap_or(s).to_string();
        let unique_base = |u: &str| cache.as_ref().and_then(|c| c.lookup(&en_name(u))).and_then(|p| p.base.clone());

        // Plano da build.
        let mut plan = Vec::new();
        let plan_file = self.plan_path.clone().or_else(|| Some(default_plan_path()).filter(|p| p.exists()));
        if let Some(bp) = plan_file.and_then(|p| BuildPlan::load(&p).ok()) {
            for b in &bp.bases {
                if let Some((base, class)) = by_base.get(&en_name(b.name()).to_lowercase()) {
                    plan.push(PlanHit { class: class.clone(), base: base.clone(), w: 1.0 });
                }
            }
            for u in &bp.uniques {
                if let Some((base, class)) = unique_base(u).and_then(|b| by_base.get(&b.to_lowercase())) {
                    plan.push(PlanHit { class: class.clone(), base: base.clone(), w: 0.6 });
                }
            }
        }

        let curated = std::fs::read(demand_path())
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .map(|d| resolve_curated(&d, &by_base, &unique_base))
            .unwrap_or_default();

        // Preços de bases/únicos no poe.ninja, por base e por classe.
        let mut base_ex: HashMap<String, f64> = HashMap::new();
        let mut class_cache: HashMap<String, Vec<f64>> = HashMap::new();
        if let Some(c) = &cache {
            for p in c.iter() {
                let Some(b) = p.base.as_deref().map(str::to_lowercase) else { continue };
                let ex = c.to_exalted(p.value);
                let e = base_ex.entry(b.clone()).or_default();
                *e = e.max(ex);
                if let Some((_, class)) = by_base.get(&b) {
                    class_cache.entry(class.clone()).or_default().push(ex);
                }
            }
        }

        let epd = cache.as_ref().map_or(0.0, |c| c.exalted_per_divine);
        let ov: HashMap<String, super::ClassOverview> = self.store.class_overview().into_iter().map(|o| (o.class.clone(), o)).collect();
        let mut class_names: Vec<String> = FIXED_CLASSES.iter().map(|c| c.to_string()).collect();
        for c in ov.keys() {
            if !class_names.contains(c) {
                class_names.push(c.clone());
            }
        }
        let classes = class_names
            .iter()
            .map(|c| {
                let o = ov.get(c);
                let mut cv = class_cache.remove(c).unwrap_or_default();
                cv.sort_by(|a, b| a.total_cmp(b));
                ClassInfo {
                    class: c.clone(),
                    records: o.map_or(0, |o| o.records),
                    median_ex: o.map_or(0.0, |o| o.median_div * epd),
                    cache_ex: cv.get(cv.len() / 2).copied().unwrap_or(0.0),
                    within_2x: gate.classes.get(c).filter(|g| g.predicted >= 50).map(|g| g.within_2x),
                    stats: self.store.class_stats(c, 8).into_iter().take(12).collect(),
                }
            })
            .collect();

        Inputs { demand: self.demand(names.as_ref(), now), plan, classes, curated, base_ex, fixed: fixed_templates(&self.en) }
    }

    pub fn ranked(&self, st: &SeedState, now: u64) -> Vec<Target> {
        let mut r = rank(&self.inputs(now), st, now);
        // Rótulos legíveis (a chave do alvo continua o id do stat).
        for t in &mut r {
            if let Some(tp) = t.template.as_mut().filter(|tp| tp.label.starts_with("explicit.")) {
                if let Some(text) = self.en.template(&tp.label) {
                    tp.label = text.to_string();
                }
            }
        }
        if let Some(c) = &self.only_class {
            r.retain(|t| &t.class == c);
        }
        r
    }
}

/// Filtros fixos por classe, resolvidos pelo texto em inglês (ids ausentes no `StatDb` são pulados).
pub fn fixed_templates(en: &StatDb) -> HashMap<String, Vec<Template>> {
    let id = |text: &str| en.find(text, ModKind::Explicit).map(|m| m.id);
    let one = |label: &str, text: &str, min: f64| id(text).map(|i| Template { label: label.to_string(), filters: vec![(i, min)], count_min: 0 });
    let res = || {
        let f: Vec<(String, f64)> = ["+20% to Fire Resistance", "+20% to Cold Resistance", "+20% to Lightning Resistance"].iter().filter_map(|t| id(t).map(|i| (i, 15.0))).collect();
        (f.len() == 3).then(|| Template { label: "2+ resistências".into(), filters: f, count_min: 2 })
    };
    let life = || one("vida", "+50 to maximum Life", 40.0);
    let es = || one("escudo de energia", "+50 to maximum Energy Shield", 40.0);
    let spirit = || one("espírito", "+30 to Spirit", 20.0);
    let ms = || one("velocidade de movimento", "20% increased Movement Speed", 20.0);
    let phys = || one("% dano físico", "100% increased Physical Damage", 80.0);
    let spell_lvl = || one("+nível de feitiços", "+3 to Level of all Spell Skills", 2.0);
    let proj_lvl = || one("+nível de projéteis", "+3 to Level of all Projectile Skills", 2.0);
    let mut m: HashMap<String, Vec<Template>> = HashMap::new();
    let mut add = |class: &str, v: Vec<Option<Template>>| m.insert(class.to_string(), v.into_iter().flatten().collect());
    add("accessory.ring", vec![life(), res()]);
    add("accessory.amulet", vec![life(), res(), spell_lvl(), spirit()]);
    add("accessory.belt", vec![life(), res()]);
    add("armour.boots", vec![ms(), life(), res(), es()]);
    add("armour.gloves", vec![life(), res(), es()]);
    add("armour.helmet", vec![life(), res(), es()]);
    add("armour.chest", vec![life(), es(), spirit(), res()]);
    add("armour.shield", vec![life(), es(), res()]);
    add("armour.focus", vec![es(), life()]);
    add("armour.quiver", vec![life(), res(), proj_lvl()]);
    for c in ["weapon.bow", "weapon.crossbow", "weapon.warstaff", "weapon.twomace"] {
        add(c, vec![phys(), proj_lvl()]);
    }
    for c in ["weapon.wand", "weapon.staff", "weapon.sceptre"] {
        add(c, vec![spell_lvl(), phys()]);
    }
    m
}

// ---------------------------------------------------------------------------------------
// Passo
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Step {
    /// Uma busca feita: alvo, descrição da faixa, anúncios baixados, anúncios novos no armazém.
    Done { target: String, band: String, fetched: usize, added: usize, total: u32 },
    /// Esperando: segundos e motivo.
    Wait { secs: u64, why: String },
    /// Sem alvo.
    Idle,
}

/// Um passo da coleta: respeita o orçamento e o estado do servidor, escolhe o melhor alvo e faz
/// uma busca de 10 anúncios. Os anúncios chegam ao armazém pelo sink do `client`.
pub fn run_step(client: &mut TradeClient, env: &Env, now: u64) -> Result<Step> {
    let mut st = SeedState::load();
    let w = st.wait_for(now);
    if w > 0 {
        return Ok(Step::Wait { secs: w, why: "orçamento de buscas".into() });
    }
    let load = trade::rate_load("search").max(trade::rate_load("fetch"));
    if load > MAX_LOAD {
        return Ok(Step::Wait { secs: 30, why: format!("limite do servidor em {:.0}%", load * 100.0) });
    }
    let ranked = env.ranked(&st, now);
    let records: HashMap<String, usize> = env.inputs(now).classes.into_iter().map(|c| (c.class, c.records)).collect();
    let Some((t, fallback)) = pick_diverse(&ranked, &records, &st.recent) else { return Ok(Step::Idle) };
    let runs = st.total_runs_of(&t.key);
    let (query, skip, band) = build_query(t, runs);
    // Gasta o orçamento antes da requisição e penaliza o alvo: se falhar, não repete já.
    st.record_search(now);
    st.bump(&t.key, now, 1.0);
    st.bump(&class_key(&t.class), now, 1.0);
    st.recent.push((t.class.clone(), fallback));
    let extra = st.recent.len().saturating_sub(CYCLE);
    st.recent.drain(..extra);
    st.save();
    let before = env.store.len();
    let res = client.seed_search(&env.league, &query, Some(&t.class), skip, 10);
    match res {
        Ok((total, fetched)) => {
            let mut st = SeedState::load();
            st.collected += fetched as u64;
            st.save();
            Ok(Step::Done { target: t.label(), band, fetched, added: env.store.len().saturating_sub(before), total })
        }
        Err(e) => {
            let mut st = SeedState::load();
            st.bump(&t.key, now, 2.0);
            st.save();
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st_with(stamps: &[u64]) -> SeedState {
        SeedState { stamps: stamps.to_vec(), ..SeedState::default() }
    }

    #[test]
    fn budget_per_minute() {
        let now = 10_000;
        assert_eq!(st_with(&[]).wait_for(now), 0);
        assert_eq!(st_with(&[now - 5]).wait_for(now), 0);
        // 2 buscas no último minuto: espera a mais antiga sair da janela.
        assert_eq!(st_with(&[now - 50, now - 5]).wait_for(now), 10);
        assert_eq!(st_with(&[now - 61, now - 5]).wait_for(now), 0);
        let mut s = SeedState::default();
        s.record_search(now);
        s.record_search(now + 20);
        assert_eq!(s.wait_for(now + 30), 30);
        assert_eq!(s.wait_for(now + 59), 1);
        assert_eq!(s.wait_for(now + 60), 0);
        assert_eq!(s.wait_for(now + 80), 0);
        assert_eq!(s.searches, 2);
        assert_eq!(s.used_in(60, now + 30), 2);
    }

    #[test]
    fn budget_per_six_hours() {
        let now = 100_000;
        // 150 buscas espalhadas (nunca 2 no mesmo minuto): trava pela janela de 6 h.
        let stamps: Vec<u64> = (0..150).map(|i| now - 21_000 + i * 100).collect();
        let s = st_with(&stamps);
        assert_eq!(s.wait_for(now), stamps[0] + SIX_H - now);
        let s149 = st_with(&stamps[1..]);
        assert_eq!(s149.wait_for(now), 0);
        // registra e poda o que saiu da janela
        let mut s = st_with(&[now - SIX_H - 1, now - 10]);
        s.record_search(now);
        assert_eq!(s.stamps.len(), 2);
    }

    #[test]
    fn runs_decay_and_bump() {
        let mut s = SeedState::default();
        s.bump("k", 1000, 1.0);
        s.bump("k", 1000, 1.0);
        assert!((s.runs_of("k", 1000) - 2.0).abs() < 1e-6);
        assert!((s.runs_of("k", 1000 + SIX_H) - 1.0).abs() < 1e-3);
        assert_eq!(s.total_runs_of("k"), 2);
        assert_eq!(s.runs_of("outro", 5), 0.0);
    }

    fn stat(id: &str, n: usize, w: f32, median: f32) -> ClassStat {
        ClassStat { id: id.into(), n, weight: w, median }
    }

    fn base_inputs() -> Inputs {
        let mut fixed = HashMap::new();
        fixed.insert("accessory.ring".to_string(), vec![Template { label: "vida".into(), filters: vec![("explicit.stat_1".into(), 40.0)], count_min: 0 }]);
        Inputs {
            classes: vec![
                ClassInfo { class: "accessory.ring".into(), records: 5000, median_ex: 10.0, within_2x: Some(0.9), ..Default::default() },
                ClassInfo { class: "armour.boots".into(), records: 20, median_ex: 10.0, ..Default::default() },
            ],
            fixed,
            ..Inputs::default()
        }
    }

    #[test]
    fn fallback_is_fixed_rotation() {
        let inp = base_inputs();
        let r = rank(&inp, &SeedState::default(), 1000);
        assert!(r[0].parts.fallback);
        assert_eq!(r[0].class, FIXED_CLASSES[0]);
        // Depois de rodar o primeiro, o segundo assume (rodízio).
        let mut st = SeedState::default();
        st.bump(&r[0].key, 1000, 1.0);
        let r2 = rank(&inp, &st, 1000);
        assert_ne!(r2[0].key, r[0].key);
    }

    #[test]
    fn demand_first_and_floor_weights() {
        let mut inp = base_inputs();
        // O usuário só consulta anéis (classe já bem coberta): a demanda manda.
        inp.demand = vec![Demand { w: 1.0, class: "accessory.ring".into(), base: Some("Ruby Ring".into()), stats: vec!["explicit.stat_1".into()] }];
        let r = rank(&inp, &SeedState::default(), 1000);
        assert!(!r[0].parts.fallback);
        assert_eq!(r[0].class, "accessory.ring");
        assert_eq!(r[0].base.as_deref(), Some("Ruby Ring"), "{}", r[0].label());
        assert!(W_DEMAND > W_PLAN && W_DEMAND > W_NEED && W_DEMAND > W_VALUE && W_DEMAND > W_CURATED);
    }

    #[test]
    fn well_covered_class_is_deprioritized() {
        let mut inp = base_inputs();
        inp.plan = vec![PlanHit { class: "armour.helmet".into(), base: "Iron Hat".into(), w: 1.0 }];
        let r = rank(&inp, &SeedState::default(), 1000);
        let plain = |c: &str| r.iter().find(|t| t.class == c && t.base.is_none() && t.template.is_none()).unwrap();
        let (ring, boots) = (plain("accessory.ring"), plain("armour.boots"));
        assert!(boots.parts.need > ring.parts.need + 0.4);
        assert!(boots.score > ring.score);
        // O plano coloca o capacete com a base do plano no topo.
        assert_eq!(r[0].class, "armour.helmet");
        assert_eq!(r[0].base.as_deref(), Some("Iron Hat"));
    }

    #[test]
    fn templates_follow_user_stats_and_learned_weight() {
        let mut inp = base_inputs();
        inp.demand = vec![
            Demand { w: 1.0, class: "armour.boots".into(), base: None, stats: vec!["explicit.stat_ms".into(), "explicit.stat_life".into()] },
            Demand { w: 1.0, class: "armour.boots".into(), base: None, stats: vec!["explicit.stat_ms".into()] },
        ];
        inp.classes[1].stats = vec![stat("explicit.stat_ms", 30, 1.5, 30.0), stat("explicit.stat_junk", 40, 0.3, 5.0), stat("explicit.stat_life", 50, 0.9, 60.0)];
        let r = rank(&inp, &SeedState::default(), 1000);
        let tmpls: Vec<&Target> = r.iter().filter(|t| t.class == "armour.boots" && t.base.is_none() && t.template.is_some()).collect();
        assert_eq!(tmpls[0].template.as_ref().unwrap().label, "explicit.stat_ms");
        // mínimo = 80% da mediana aprendida
        assert_eq!(tmpls[0].template.as_ref().unwrap().filters[0].1, 24.0);
        // sempre há um baseline sem filtro por classe
        assert!(r.iter().any(|t| t.class == "armour.boots" && t.template.is_none() && t.base.is_none()));
    }

    #[test]
    fn curated_weights_resolve_and_rank() {
        let mut by_base = HashMap::new();
        by_base.insert("ruby ring".to_string(), ("Ruby Ring".to_string(), "accessory.ring".to_string()));
        by_base.insert("vile robe".to_string(), ("Vile Robe".to_string(), "armour.chest".to_string()));
        let doc = json!({"updated": "2026-12-21", "bases": {"Ruby Ring": 3, "Desconhecida": 9}, "uniques": {"Manto": 6}, "stats": {"explicit.stat_9": 2}, "classes": {"armour.boots": 1}});
        let cur = resolve_curated(&doc, &by_base, &|u| (u == "Manto").then(|| "Vile Robe".to_string()));
        assert_eq!(cur.bases[&("armour.chest".to_string(), "Vile Robe".to_string())], 1.0);
        assert_eq!(cur.bases[&("accessory.ring".to_string(), "Ruby Ring".to_string())], 0.5);
        assert_eq!(cur.classes["armour.chest"], 1.0);
        assert!((cur.stats["explicit.stat_9"] - 1.0 / 3.0).abs() < 1e-9);
        assert!(!cur.bases.keys().any(|k| k.1 == "Desconhecida"));
        // Sem histórico, mas com pesos curados: não é a rotação fixa.
        let inp = Inputs { curated: cur, ..base_inputs() };
        let r = rank(&inp, &SeedState::default(), 1000);
        assert!(!r[0].parts.fallback);
        assert_eq!(r[0].class, "armour.chest");
        assert_eq!(r[0].base.as_deref(), Some("Vile Robe"));
        assert!(r[0].parts.curated > 0.9);
    }


    #[test]
    fn cycle_stays_diverse_when_demand_is_all_one_class() {
        let mut inp = base_inputs();
        inp.classes.push(ClassInfo { class: "weapon.dagger".into(), records: 5000, median_ex: 10.0, within_2x: Some(0.5), ..Default::default() });
        for c in FIXED_CLASSES.iter().filter(|c| **c != "accessory.ring" && **c != "armour.boots") {
            inp.classes.push(ClassInfo { class: c.to_string(), records: 50, median_ex: 5.0, ..Default::default() });
        }
        for b in ["Adaga A", "Adaga B", "Adaga C"] {
            inp.demand.push(Demand { w: 5.0, class: "weapon.dagger".into(), base: Some(b.into()), stats: vec![] });
        }
        let records: HashMap<String, usize> = inp.classes.iter().map(|c| (c.class.clone(), c.records)).collect();
        let mut st = SeedState::default();
        let mut picks: Vec<(String, bool)> = Vec::new();
        for i in 0..40u64 {
            let now = 1000 + i * 30;
            let ranked = rank(&inp, &st, now);
            let (t, fb) = pick_diverse(&ranked, &records, &st.recent).unwrap();
            let (class, key) = (t.class.clone(), t.key.clone());
            st.bump(&key, now, 1.0);
            st.bump(&class_key(&class), now, 1.0);
            st.recent.push((class.clone(), fb));
            let extra = st.recent.len().saturating_sub(CYCLE);
            st.recent.drain(..extra);
            picks.push((class, fb));
        }
        for w in picks.windows(CYCLE) {
            let top = w.iter().filter(|(c, _)| c == "weapon.dagger").count();
            let fb = w.iter().filter(|(_, f)| *f).count();
            let distinct: std::collections::HashSet<&str> = w.iter().map(|(c, _)| c.as_str()).collect();
            assert!(top <= 4, "adagas demais: {top} em {w:?}");
            assert!(fb >= 3, "rotação fixa de menos: {fb} em {w:?}");
            assert!(distinct.len() >= 4, "pouca variedade: {distinct:?}");
        }
        // Com todas as classes comuns acima de 300 registros a rotação fixa deixa de ser reservada.
        let full: HashMap<String, usize> = FIXED_CLASSES.iter().map(|c| (c.to_string(), 500)).collect();
        let ranked = rank(&inp, &SeedState::default(), 5000);
        assert!(!pick_diverse(&ranked, &full, &[]).unwrap().1);
    }
    #[test]
    fn query_bands_cover_cheap_and_expensive() {
        let t = Target {
            key: "k".into(),
            class: "accessory.ring".into(),
            base: None,
            template: Some(Template { label: "r".into(), filters: vec![("explicit.stat_1".into(), 15.0), ("explicit.stat_2".into(), 15.0)], count_min: 2 }),
            score: 1.0,
            effective: 1.0,
            parts: Parts::default(),
        };
        let (q0, s0, _) = build_query(&t, 0);
        assert_eq!(s0, 0);
        assert_eq!(q0["sort"]["price"], "asc");
        assert_eq!(q0.pointer("/query/status/option").unwrap(), "securable");
        assert_eq!(q0.pointer("/query/filters/trade_filters/filters/price/min").unwrap(), 2.0);
        assert_eq!(q0.pointer("/query/stats/0/type").unwrap(), "count");
        assert_eq!(q0.pointer("/query/filters/type_filters/filters/category/option").unwrap(), "accessory.ring");
        let (q3, _, _) = build_query(&t, 3);
        assert!(q3.pointer("/query/filters/trade_filters").is_none());
        let (q4, _, _) = build_query(&t, 4);
        assert_eq!(q4.pointer("/query/filters/trade_filters/filters/price/option").unwrap(), "divine");
        assert_eq!(q4.pointer("/query/status/option").unwrap(), "online");
        let (q6, _, _) = build_query(&t, 6);
        assert_eq!(q6["sort"]["price"], "desc");
        // Segunda volta: outro deslocamento.
        assert_eq!(build_query(&t, BANDS.len() as u32).1, 10);
        assert_eq!(build_query(&t, 2 * BANDS.len() as u32).1, 20);
        let mut tb = t.clone();
        tb.base = Some("Ruby Ring".into());
        let (qb, _, _) = build_query(&tb, 0);
        assert_eq!(qb.pointer("/query/type").unwrap(), "Ruby Ring");
        assert!(qb.pointer("/query/filters/type_filters/filters/category").is_none());
        // ~20% por sussurro
        let online = (0..100).filter(|&i| status_for(i) == "online").count();
        assert_eq!(online, 20);
    }
}

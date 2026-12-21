//! Otimizador de build: habilidade principal -> suportes -> árvore -> ajustes, com o PoB como avaliador.
//!
//! Tudo determinístico (mesma entrada, mesma saída): candidatos em ordem fixa (nome/id) e empates
//! resolvidos pela ordem. O Lua (`exc.opt_*` em `lua/exc.lua`) só lista e mede; as decisões ficam aqui.
//!
//! Algoritmo:
//! 1. Build vazia `Classe/Ascendência@nível`, gema principal, atributo dos nós de atributo = maior
//!    requisito da gema.
//! 2. Equipamento-modelo "barato" (`exc.budget_gear`): bases do nível, vida e resistências no máximo
//!    (75% com a penalidade de -60%), arma e poucos mods de dano conforme as tags da habilidade.
//! 3. Perfil de inimigo do `bench` sobre a configuração padrão do PoB: pinnacle, ou mapping quando o
//!    objetivo é clear.
//! 4. Suportes, guloso: mede cada suporte compatível (regra do próprio PoB) e fica com o de maior ganho
//!    do objetivo, até `max_supports` ou até nenhum ganhar.
//! 5. Árvore, busca em feixe (largura `beam`): a cada passo, cada estado mede os "pedaços" alcançáveis
//!    (caminho inteiro até um notável/keystone/opção a até `max_dist` nós, ou um nó pequeno vizinho) com a
//!    calculadora rápida do PoB; ganho = ln(objetivo novo / objetivo atual) / pontos do pedaço. Cada estado
//!    gera os `beam` melhores filhos; ficam os `beam` filhos de maior ganho médio por ponto. Termina sem
//!    pontos ou sem ganho; no limite de avaliações vira gulosa até gastar os pontos. Sem nenhum ganho de
//!    objetivo, gasta pontos em vida+ES. Cada alvo guarda os nós medidos (a árvore é reposta igual), e cada
//!    estado passa pelo cálculo completo, que é o que cria e remove as habilidades concedidas por nós
//!    (a calculadora rápida não as vê nos candidatos).
//! 6. Suportes de novo, com a árvore pronta (fica o conjunto de maior objetivo).
//! 7. Trocas: tira o notável que menos rende por ponto, preenche os pontos sem ele e mantém se melhorar.
//!    Até `swaps` rodadas; para quando as 3 piores não melhoram.
//! 8. Atributos: os nós de atributo cobrem primeiro o que falta para gemas e itens; o resto vai para o
//!    atributo que mais rende. O que os nós não cobrem vira mod de atributo no equipamento-modelo.
//!
//! Objetivos (todos multiplicados por pen(EHP/ehp_min) x pen(golpe-mín/min_hit), pen(x) = min(1, x)²):
//! - `dps`: DPS no pinnacle;
//! - `forca`: a nota do `bench` em escala fixa (`combine` de DPS, EHP, golpe máximo e movimento);
//! - `clear`: índice de clear do `bench` (perfil mapping), com o DPS só para desempatar;
//! - `ambos`: média geométrica de `forca` e do clear; na busca, o dano de mapa é estimado a partir do
//!   dano no pinnacle pela razão medida depois dos suportes.
//! O número final de cada objetivo vem sempre do `bench` da build pronta.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use anyhow::{Result, bail};
use mlua::LuaSerdeExt;
use serde::{Deserialize, Serialize};

use crate::bench::{self, BenchBuild};
use crate::{L, Pob};

/// Pontos passivos no nível `level` (PoB: nível - 1 + 24 de missões).
pub fn passive_points(level: u32) -> u32 {
    level.saturating_sub(1) + 24
}
pub const ASC_POINTS: u32 = 8;
/// Notáveis piores tentados em cada rodada de troca.
const SWAP_TRIES: usize = 3;
/// Versão do algoritmo: muda a chave dos resultados guardados.
const VERSION: &str = "v2";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Objective {
    #[default]
    Dps,
    Forca,
    Clear,
    Ambos,
}

impl Objective {
    pub fn parse(s: &str) -> Result<Objective> {
        match s.trim().to_lowercase().as_str() {
            "dps" => Ok(Objective::Dps),
            "forca" | "força" => Ok(Objective::Forca),
            "clear" => Ok(Objective::Clear),
            "ambos" => Ok(Objective::Ambos),
            o => bail!("objetivo '{o}' desconhecido (use dps, forca, clear ou ambos)"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Objective::Dps => "dps",
            Objective::Forca => "forca",
            Objective::Clear => "clear",
            Objective::Ambos => "ambos",
        }
    }

    fn uses_clear(self) -> bool {
        matches!(self, Objective::Clear | Objective::Ambos)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptParams {
    pub class: String,
    pub ascend: String,
    pub level: u32,
    pub skill: String,
    pub objective: Objective,
    pub max_supports: usize,
    pub beam: usize,
    pub max_dist: u32,
    /// EHP mínimo (0 = sem restrição).
    pub ehp_min: f64,
    /// Menor golpe máximo mínimo (0 = sem restrição).
    pub min_hit: f64,
    /// Limite de avaliações de nós da árvore.
    pub max_evals: usize,
    pub gear: bool,
    /// Rodadas de troca de notáveis.
    pub swaps: usize,
    /// Refaz os suportes depois da árvore.
    pub resupport: bool,
}

impl Default for OptParams {
    fn default() -> Self {
        OptParams {
            class: String::new(),
            ascend: String::new(),
            level: 90,
            skill: String::new(),
            objective: Objective::Dps,
            max_supports: 5,
            beam: 3,
            max_dist: 8,
            ehp_min: 0.0,
            min_hit: 0.0,
            max_evals: 20_000,
            gear: true,
            swaps: 6,
            resupport: true,
        }
    }
}

impl OptParams {
    /// Árvore gulosa e menos trocas: para varrer muitas combinações.
    pub fn rapido(&mut self) {
        self.beam = 1;
        self.swaps = self.swaps.min(2);
        self.max_evals = self.max_evals.min(12_000);
    }

    /// Identifica a combinação e os parâmetros que mudam o resultado.
    pub fn key(&self, pob_tag: &str) -> String {
        format!(
            "{VERSION}|{pob_tag}|{}/{}@{}|{}|{}|sup{} feixe{} dist{} aval{} trocas{}{}|ehp{} golpe{} equip{}",
            self.class,
            self.ascend,
            self.level,
            self.skill,
            self.objective.name(),
            self.max_supports,
            self.beam,
            self.max_dist,
            self.max_evals,
            self.swaps,
            if self.resupport { "+re" } else { "" },
            self.ehp_min,
            self.min_hit,
            u8::from(self.gear),
        )
    }
}

/// Uma medição do Lua (`opt_stats`).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Row {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub id: Option<u32>,
    #[serde(default)]
    pub cost: Option<u32>,
    #[serde(default)]
    pub dps: f64,
    #[serde(default)]
    pub ehp: f64,
    #[serde(default)]
    pub life: f64,
    #[serde(default)]
    pub es: f64,
    #[serde(default)]
    pub maxhit: f64,
    /// Velocidade de movimento, % acima do base.
    #[serde(default, rename = "move")]
    pub move_pct: f64,
    /// Entradas do índice de clear (só quando o objetivo usa).
    #[serde(default, skip_serializing)]
    pub clear: Option<BTreeMap<String, f64>>,
    /// Nós que o candidato acrescenta (o caminho medido).
    #[serde(default, skip_serializing)]
    pub path: Vec<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TreeState {
    pub points: u32,
    pub asc_points: u32,
    pub stats: Row,
    /// Nós de cada alvo.
    pub paths: Vec<Vec<u32>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TreeCand {
    /// Alvo: id do nó (mais a variante escolhida, nos nós com variantes).
    pub id: u32,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub cost: u32,
    pub asc: bool,
}

/// Atributos da build (For, Des, Int) e os requisitos de gemas e itens.
#[derive(Debug, Clone, Deserialize)]
pub struct AttrState {
    pub nodes: Vec<u32>,
    pub have: [f64; 3],
    pub req: [f64; 3],
}

impl AttrState {
    pub fn deficit(&self) -> [f64; 3] {
        std::array::from_fn(|i| (self.req[i] - self.have[i]).max(0.0))
    }

    pub fn ok(&self) -> bool {
        self.deficit().iter().all(|d| *d <= 0.0)
    }
}

impl Pob {
    pub fn apply_profile(&self, p: &bench::ProfileDef) -> Result<()> {
        let arg = self.lua.to_value(&p.to_lua_json()).l()?;
        self.call("apply_profile", arg)
    }

    /// Equipa o equipamento-modelo (trocando o anterior), com o atributo que faltar. Devolve slot -> base.
    pub fn budget_gear(&self, extra: [f64; 3]) -> Result<BTreeMap<String, String>> {
        let v: mlua::Value = self.call("budget_gear", extra.to_vec())?;
        self.lua.from_value(v).l()
    }

    pub fn set_attribute_pref(&self) -> Result<u32> {
        self.call("set_attribute_pref", ())
    }

    pub fn recalc(&self) -> Result<()> {
        self.call("recalc", ())
    }

    fn opt_value<T: serde::de::DeserializeOwned>(&self, f: &str, args: impl mlua::IntoLuaMulti) -> Result<T> {
        let v: mlua::Value = self.call(f, args)?;
        self.lua.from_value(v).l()
    }

    pub fn opt_support_candidates(&self) -> Result<Vec<String>> {
        self.opt_value("opt_support_candidates", ())
    }

    pub fn opt_eval_supports(&self, names: &[String]) -> Result<Vec<Row>> {
        self.opt_value("opt_eval_supports", names.to_vec())
    }

    pub fn opt_add_support(&self, name: &str) -> Result<()> {
        self.call("opt_add_support", name)
    }

    pub fn opt_clear_supports(&self) -> Result<()> {
        self.call("opt_clear_supports", ())
    }

    pub fn opt_clear_base(&self) -> Result<()> {
        self.call("opt_clear_base", ())
    }

    /// Números do cálculo completo atual.
    pub fn opt_snapshot(&self) -> Result<Row> {
        self.opt_value("opt_snapshot", ())
    }

    pub fn opt_mark_base(&self) -> Result<()> {
        self.call("opt_mark_base", ())
    }

    /// Árvore = base + `targets`; `paths` são os nós já medidos de cada alvo (vazio: caminho mais curto).
    pub fn opt_set_tree(&self, targets: &[u32], paths: &[Vec<u32>]) -> Result<TreeState> {
        self.opt_value("opt_set_tree", (targets.to_vec(), paths.to_vec()))
    }

    pub fn opt_tree_candidates(&self, max_dist: u32) -> Result<Vec<TreeCand>> {
        self.opt_value("opt_tree_candidates", max_dist)
    }

    pub fn opt_eval_nodes(&self, ids: &[u32], ehp: bool) -> Result<Vec<Row>> {
        self.opt_value("opt_eval_nodes", (ids.to_vec(), ehp))
    }

    pub fn opt_attr_state(&self) -> Result<AttrState> {
        self.opt_value("opt_attr_state", ())
    }

    pub fn opt_set_attributes(&self, ids: &[u32], choice: &[u32]) -> Result<AttrState> {
        self.opt_value("opt_set_attributes", (ids.to_vec(), choice.to_vec()))
    }

    /// (classe, ascendência) jogáveis.
    pub fn opt_ascendancies(&self) -> Result<Vec<(String, String)>> {
        self.new_build("", "", 1)?;
        let v: Vec<Vec<String>> = self.opt_value("opt_ascendancies", ())?;
        Ok(v.into_iter().filter_map(|p| Some((p.first()?.clone(), p.get(1)?.clone()))).collect())
    }

    /// Gemas de habilidade ativa (causem dano ou não).
    pub fn opt_skill_gems(&self) -> Result<Vec<String>> {
        self.new_build("", "", 1)?;
        self.opt_value("opt_skill_gems", ())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SupportStep {
    pub name: String,
    pub dps_before: f64,
    pub dps_after: f64,
    pub candidates: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TreeStep {
    pub step: usize,
    pub id: u32,
    pub name: String,
    pub kind: String,
    pub cost: u32,
    pub dps: f64,
    pub ehp: f64,
    pub points: u32,
    pub asc: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Swap {
    pub removed: String,
    pub added: Vec<String>,
    pub before: f64,
    pub after: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OptResult {
    pub params: OptParams,
    pub attribute: u32,
    /// Nós de atributo em For, Des e Int.
    pub attribute_nodes: [u32; 3],
    /// Atributo que veio de mods no equipamento-modelo.
    pub gear_attribute: [f64; 3],
    /// Gemas e itens com os requisitos atendidos.
    pub reqs_ok: bool,
    pub gear: BTreeMap<String, String>,
    pub supports: Vec<SupportStep>,
    /// O segundo passe de suportes mudou o conjunto.
    pub resupported: bool,
    pub tree: Vec<TreeStep>,
    pub swaps: Vec<Swap>,
    pub points: u32,
    pub points_budget: u32,
    pub asc_points: u32,
    pub start: Row,
    pub after_supports: Row,
    pub after_tree: Row,
    pub end: Row,
    pub support_evals: usize,
    pub tree_evals: usize,
    pub tree_states: usize,
    pub eval_ms: f64,
    pub secs: f64,
    pub capped: bool,
    pub code: String,
    /// Benchmark da build final (mesmo do `exc build bench`), com o índice de clear.
    pub bench: BenchBuild,
    /// Valor do objetivo medido no benchmark (sem penalidade).
    pub value: f64,
    /// EHP e golpe máximo mínimos atendidos.
    pub meets: bool,
}

fn pen(x: f64, thr: f64) -> f64 {
    if thr <= 0.0 { 1.0 } else { (x / thr).clamp(0.0, 1.0).powi(2) }
}

/// Nota de força em escala fixa (a do `bench` com menos de 5 builds).
fn strength(dps: f64, ehp: f64, maxhit: f64, mov: f64) -> f64 {
    bench::combine(
        bench::reference(dps, bench::REF_DPS),
        bench::reference(ehp, bench::REF_EHP),
        bench::reference(maxhit, bench::REF_MIN_HIT),
        bench::reference(mov, bench::REF_MOVE),
    )
    .0
}

#[derive(Debug, Clone)]
struct Scorer {
    objective: Objective,
    ehp_min: f64,
    min_hit: f64,
    /// `ambos`: (dano de mapa / dano no pinnacle, vida do monstro de mapa, nível).
    mapping: Option<(f64, f64, f64)>,
}

impl Scorer {
    fn clear_value(&self, r: &Row) -> f64 {
        let Some(c) = &r.clear else { return 0.0 };
        let Some((ratio, life, level)) = self.mapping else { return bench::Clear::from_stats(c).value };
        let mut c = c.clone();
        for k in ["AverageDamage", "TotalDot", "IgniteDPS", "BleedDPS", "PoisonDPS", "Minion_AverageDamage", "Minion_TotalDot"] {
            if let Some(v) = c.get_mut(k) {
                *v *= ratio;
            }
        }
        c.insert("Clear_monster_life".into(), life);
        c.insert("Clear_enemy_level".into(), level);
        bench::Clear::from_stats(&c).value
    }

    fn value(&self, r: &Row, ehp: f64, maxhit: f64) -> f64 {
        // Com o índice de clear saturado (abate em um golpe), o DPS desempata.
        let tie = || r.dps.max(1.0).powf(0.02);
        let v = match self.objective {
            Objective::Dps => r.dps,
            Objective::Forca => strength(r.dps, ehp, maxhit, r.move_pct),
            Objective::Clear => self.clear_value(r) * tie(),
            Objective::Ambos => (strength(r.dps, ehp, maxhit, r.move_pct) * bench::reference(self.clear_value(r), bench::REF_CLEAR)).max(0.0).sqrt() * tie(),
        };
        v * pen(ehp, self.ehp_min) * pen(maxhit, self.min_hit)
    }

    /// Valor de uma medição completa.
    fn full(&self, r: &Row) -> f64 {
        self.value(r, r.ehp, r.maxhit)
    }

    /// A busca precisa do EHP exato de cada candidato (mais lento), não da estimativa por vida+ES.
    fn needs_ehp(&self) -> bool {
        matches!(self.objective, Objective::Forca | Objective::Ambos) || self.ehp_min > 0.0 || self.min_hit > 0.0
    }

    /// Valor de um candidato medido sem EHP: EHP e golpe máximo acompanham vida+ES.
    fn estimate(&self, r: &Row, base: &Row) -> (f64, f64) {
        let scale = (r.life + r.es).max(1.0) / (base.life + base.es).max(1.0);
        let ehp = base.ehp * scale;
        (self.value(r, ehp, base.maxhit * scale), ehp)
    }
}

#[derive(Debug, Clone, Default)]
struct State {
    /// Alvos na ordem de alocação (cada um traz o próprio caminho).
    targets: Vec<u32>,
    /// Nós que cada alvo acrescentou (um por alvo).
    paths: Vec<Vec<u32>>,
    /// Passos com nome, para o relatório (um por alvo).
    steps: Vec<TreeStep>,
    obj: f64,
    points: u32,
}

impl State {
    fn without(&self, i: usize) -> State {
        let mut s = self.clone();
        s.targets.remove(i);
        s.paths.remove(i);
        s.steps.remove(i);
        s
    }
}

fn log_gain(new: f64, old: f64) -> f64 {
    if old > 0.0 && new > 0.0 {
        (new / old).ln()
    } else if new > old {
        1.0
    } else {
        0.0
    }
}

struct Ctx<'a> {
    pob: &'a Pob,
    p: &'a OptParams,
    scorer: Scorer,
    support_evals: usize,
    tree_evals: usize,
    tree_states: usize,
    eval_time: f64,
    /// A partir de tantas avaliações a busca vira gulosa (termina de gastar os pontos) e para no dobro.
    eval_limit: usize,
    capped: bool,
    /// Objetivo e pontos da árvore vazia.
    obj0: f64,
    points0: u32,
}

impl Ctx<'_> {
    fn budget(&self) -> u32 {
        passive_points(self.p.level)
    }

    fn snapshot(&self) -> Result<Row> {
        if self.p.objective.uses_clear() {
            self.pob.opt_clear_base()?;
        }
        self.pob.opt_snapshot()
    }

    /// Suportes um a um enquanto o objetivo subir.
    fn greedy_supports(&mut self, progress: &mut dyn FnMut(&str)) -> Result<Vec<SupportStep>> {
        let mut out = Vec::new();
        let mut now = self.snapshot()?;
        for _ in 0..self.p.max_supports {
            let cands = self.pob.opt_support_candidates()?;
            if cands.is_empty() {
                break;
            }
            let t = Instant::now();
            let rows = self.pob.opt_eval_supports(&cands)?;
            self.eval_time += t.elapsed().as_secs_f64();
            self.support_evals += rows.len();
            // Linhas vêm na ordem dos nomes: `>` estrito mantém o primeiro em empate.
            let mut best: Option<(f64, &Row)> = None;
            let cur = self.scorer.full(&now);
            for r in &rows {
                let v = self.scorer.estimate(r, &now).0;
                if v > cur * (1.0 + 1e-9) && best.is_none_or(|b| v > b.0) {
                    best = Some((v, r));
                }
            }
            let Some((_, b)) = best else { break };
            let name = b.name.clone().unwrap_or_default();
            self.pob.opt_add_support(&name)?;
            let next = self.snapshot()?;
            progress(&format!("suporte: {name} ({} candidatos) DPS {:.0} -> {:.0}", cands.len(), now.dps, next.dps));
            out.push(SupportStep { name, dps_before: now.dps, dps_after: next.dps, candidates: cands.len() });
            now = next;
        }
        Ok(out)
    }

    /// Busca em feixe a partir de `start`, sem os alvos de `banned`. Devolve o melhor estado final (medido exato).
    fn grow(&mut self, start: State, width: usize, banned: &BTreeSet<u32>, progress: Option<&mut dyn FnMut(&str)>) -> Result<State> {
        let width = width.max(1);
        let exact_ehp = self.scorer.needs_ehp();
        let mut progress = progress;
        let mut beam = vec![start.clone()];
        let mut finals: Vec<State> = Vec::new();
        let mut step = start.steps.len();
        while !beam.is_empty() {
            step += 1;
            let width = if self.tree_evals >= self.eval_limit {
                self.capped = true;
                1
            } else {
                width
            };
            beam.truncate(width);
            let mut children: Vec<(f64, State)> = Vec::new();
            for st in &beam {
                let ts = self.pob.opt_set_tree(&st.targets, &st.paths)?;
                self.tree_states += 1;
                let budget = self.budget();
                if ts.points > budget || ts.asc_points > ASC_POINTS {
                    continue;
                }
                let base = &ts.stats;
                let obj = self.scorer.full(base);
                let mut exact = st.clone();
                exact.obj = obj;
                exact.points = ts.points;
                exact.paths = ts.paths.clone();
                if self.tree_evals >= self.eval_limit.saturating_mul(2) {
                    finals.push(exact);
                    continue;
                }
                let cands: Vec<TreeCand> = self
                    .pob
                    .opt_tree_candidates(self.p.max_dist)?
                    .into_iter()
                    .filter(|c| !banned.contains(&c.id))
                    .filter(|c| if c.asc { ts.asc_points + c.cost <= ASC_POINTS } else { ts.points + c.cost <= budget })
                    .collect();
                if cands.is_empty() {
                    finals.push(exact);
                    continue;
                }
                let ids: Vec<u32> = cands.iter().map(|c| c.id).collect();
                let t = Instant::now();
                let rows = self.pob.opt_eval_nodes(&ids, exact_ehp)?;
                self.eval_time += t.elapsed().as_secs_f64();
                self.tree_evals += rows.len();
                let by_id: BTreeMap<u32, &TreeCand> = cands.iter().map(|c| (c.id, c)).collect();
                let le0 = (base.life + base.es).max(1.0);
                // (ganho por ponto, alvo, objetivo medido, dps, ehp, caminho)
                let mut scored: Vec<(f64, u32, f64, f64, f64, &[u32])> = Vec::new();
                for r in &rows {
                    let Some(id) = r.id else { continue };
                    let cost = r.cost.unwrap_or(1).max(1) as f64;
                    let (o, ehp) = if exact_ehp { (self.scorer.full(r), r.ehp) } else { self.scorer.estimate(r, base) };
                    let mut g = log_gain(o, obj) / cost;
                    if g <= 1e-12 {
                        // Sem ganho de objetivo: vida+ES por ponto, com peso mínimo (só desempata o resto dos pontos).
                        let d = (r.life + r.es).max(1.0) / le0 - 1.0;
                        g = if d > 1e-9 && r.dps >= base.dps * (1.0 - 1e-9) && o >= obj * (1.0 - 1e-9) { 1e-6 * d / cost } else { 0.0 };
                    }
                    // Ponto de ascendência não serve para outra coisa: gasta mesmo sem ganho medido (a calculadora
                    // rápida não vê habilidades concedidas por nós; o cálculo completo do próximo estado vê).
                    if g <= 0.0 && by_id[&id].asc && o >= obj * (1.0 - 1e-9) {
                        g = 1e-9 / cost;
                    }
                    if g > 0.0 {
                        scored.push((g, id, o.max(obj), r.dps, ehp, &r.path));
                    }
                }
                scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
                if scored.is_empty() {
                    finals.push(exact);
                    continue;
                }
                for &(_, id, o, dps, ehp, path) in scored.iter().take(width) {
                    let c = by_id[&id];
                    let mut child = exact.clone();
                    child.targets.push(id);
                    child.paths.push(path.to_vec());
                    child.obj = o;
                    child.points = if c.asc { exact.points } else { exact.points + c.cost };
                    child.steps.push(TreeStep { step, id, name: c.name.clone(), kind: c.kind.clone(), cost: c.cost, dps, ehp, points: child.points, asc: c.asc });
                    // Pontos de ascendência contam como os outros no ganho médio (orçamento separado).
                    let asc_spent: u32 = child.steps.iter().filter(|s| s.asc).map(|s| s.cost).sum();
                    let spent = (child.points.saturating_sub(self.points0) + asc_spent).max(1) as f64;
                    children.push((log_gain(o, self.obj0) / spent, child));
                }
            }
            // Dedup pelo conjunto de alvos; mantém os `width` de maior ganho médio por ponto (empate: alvos).
            children.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.targets.cmp(&b.1.targets)));
            let mut seen: BTreeSet<Vec<u32>> = BTreeSet::new();
            let mut next = Vec::new();
            for (_, c) in children {
                let mut key = c.targets.clone();
                key.sort_unstable();
                if seen.insert(key) {
                    next.push(c);
                    if next.len() >= width {
                        break;
                    }
                }
            }
            if let (Some(out), Some(b)) = (progress.as_mut(), next.first()) {
                if let Some(s) = b.steps.last() {
                    out(&format!(
                        "passo {step}: {} ({} {}, +{} pts) DPS {:.0} EHP~{:.0} | {} pts | {} avaliações",
                        s.name, s.kind, s.id, s.cost, s.dps, s.ehp, b.points, self.tree_evals
                    ));
                }
            }
            beam = next;
        }
        // Empate no objetivo: a árvore que gastou mais.
        finals.sort_by(|a, b| b.obj.total_cmp(&a.obj).then(b.targets.len().cmp(&a.targets.len())).then_with(|| a.targets.cmp(&b.targets)));
        Ok(finals.into_iter().next().unwrap_or(start))
    }

    /// Troca o notável que menos rende por outra coisa, enquanto o objetivo subir.
    fn swap(&mut self, mut best: State, progress: &mut dyn FnMut(&str)) -> Result<(State, Vec<Swap>)> {
        let mut swaps = Vec::new();
        for _ in 0..self.p.swaps {
            let ts = self.pob.opt_set_tree(&best.targets, &best.paths)?;
            best.paths = ts.paths;
            best.obj = self.scorer.full(&ts.stats);
            best.points = ts.points;
            let spent = ts.points + ts.asc_points;
            // (perda de objetivo por ponto liberado, índice)
            let mut weak: Vec<(f64, usize)> = Vec::new();
            for i in 0..best.targets.len() {
                if best.steps[i].kind == "Normal" {
                    continue;
                }
                let w = best.without(i);
                let t = self.pob.opt_set_tree(&w.targets, &w.paths)?;
                self.tree_states += 1;
                let freed = spent.saturating_sub(t.points + t.asc_points);
                if freed == 0 || t.points > self.budget() || t.asc_points > ASC_POINTS {
                    continue;
                }
                weak.push((log_gain(best.obj, self.scorer.full(&t.stats)) / freed as f64, i));
            }
            weak.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let mut accepted = false;
            for &(_, i) in weak.iter().take(SWAP_TRIES) {
                let banned = BTreeSet::from([best.targets[i]]);
                let start = best.without(i);
                let kept = start.targets.len();
                // Cada tentativa tem o próprio limite (a árvore pode ter gastado o dela).
                self.eval_limit = self.tree_evals + self.p.max_evals / 4;
                let found = self.grow(start, 1, &banned, None)?;
                if found.obj > best.obj * (1.0 + 1e-6) {
                    let removed = best.steps[i].name.clone();
                    let added: Vec<String> = found.steps.iter().skip(kept).map(|s| s.name.clone()).collect();
                    progress(&format!("troca: -{removed} +{} (objetivo {:.0} -> {:.0})", added.join(", "), best.obj, found.obj));
                    swaps.push(Swap { removed, added, before: best.obj, after: found.obj });
                    best = found;
                    accepted = true;
                    break;
                }
            }
            if !accepted {
                break;
            }
        }
        Ok((best, swaps))
    }

    /// Distribui os nós de atributo e, se faltar, pede o resto ao equipamento.
    fn attributes(&mut self, primary: u32, gear: &mut BTreeMap<String, String>) -> Result<([u32; 3], [f64; 3], bool)> {
        /// Valor de um nó de atributo.
        const NODE: f64 = 5.0;
        let primary = primary.clamp(1, 3);
        self.pob.recalc()?;
        let mut st = self.pob.opt_attr_state()?;
        let ids = st.nodes.clone();
        let mut choice = vec![primary; ids.len()];
        st = self.pob.opt_set_attributes(&ids, &choice)?;
        // Quanto falta sem contar os nós.
        let mut need: [f64; 3] = std::array::from_fn(|i| {
            let from_nodes = NODE * choice.iter().filter(|c| **c == i as u32 + 1).count() as f64;
            (st.req[i] - (st.have[i] - from_nodes)).max(0.0)
        });
        // Um nó por vez para o maior buraco.
        let mut used = 0;
        while used < ids.len() {
            let i = (0..3).max_by(|a, b| need[*a].total_cmp(&need[*b]).then(b.cmp(a))).unwrap_or(0);
            if need[i] <= 0.0 {
                break;
            }
            choice[used] = i as u32 + 1;
            need[i] -= NODE;
            used += 1;
        }
        // O resto vai todo para o atributo que mais rende (empate: o principal).
        if used < ids.len() {
            let mut best: Option<(f64, u32)> = None;
            for a in [primary, 1, 2, 3] {
                choice[used..].fill(a);
                st = self.pob.opt_set_attributes(&ids, &choice)?;
                if !st.ok() && best.is_some() {
                    continue;
                }
                let v = self.scorer.full(&self.snapshot()?);
                if best.is_none_or(|b| v > b.0 * (1.0 + 1e-9)) {
                    best = Some((v, a));
                }
            }
            choice[used..].fill(best.map_or(primary, |b| b.1));
        }
        st = self.pob.opt_set_attributes(&ids, &choice)?;
        let mut extra = [0.0f64; 3];
        for _ in 0..2 {
            if st.ok() || !self.p.gear {
                break;
            }
            let d = st.deficit();
            extra = std::array::from_fn(|i| extra[i] + d[i].ceil());
            *gear = self.pob.budget_gear(extra)?;
            st = self.pob.opt_attr_state()?;
        }
        let count: [u32; 3] = std::array::from_fn(|i| choice.iter().filter(|c| **c == i as u32 + 1).count() as u32);
        Ok((count, extra, st.ok()))
    }
}

/// Valor do objetivo lido do benchmark de uma build.
pub fn bench_value(objective: Objective, b: &BenchBuild) -> f64 {
    match objective {
        Objective::Dps => b.primary().map_or(0.0, |m| m.dps),
        Objective::Forca => b.score.value,
        Objective::Clear => b.clear.as_ref().map_or(0.0, |c| c.value),
        Objective::Ambos => b.score.both,
    }
}

/// Roda o otimizador no PoB (estado da build é substituído). `progress` recebe linhas de andamento.
pub fn optimize(pob: &Pob, p: &OptParams, progress: &mut dyn FnMut(&str)) -> Result<OptResult> {
    let t0 = Instant::now();
    if p.skill.trim().is_empty() {
        bail!("habilidade principal vazia");
    }
    pob.new_build(&p.class, &p.ascend, p.level)?;
    pob.add_skill(&[p.skill.clone()], None)?;
    let attribute = pob.set_attribute_pref()?;
    let mut gear = if p.gear { pob.budget_gear([0.0; 3])? } else { BTreeMap::new() };
    let profile = if p.objective == Objective::Clear { bench::mapping() } else { bench::pinnacle() };
    pob.apply_profile(&profile)?;
    let mut ctx = Ctx {
        pob,
        p,
        scorer: Scorer { objective: p.objective, ehp_min: p.ehp_min, min_hit: p.min_hit, mapping: None },
        support_evals: 0,
        tree_evals: 0,
        tree_states: 0,
        eval_time: 0.0,
        eval_limit: p.max_evals,
        capped: false,
        obj0: 0.0,
        points0: 0,
    };
    let start = ctx.snapshot()?;
    progress(&format!("início: DPS {:.0} EHP {:.0} (equipamento-modelo: {} peças)", start.dps, start.ehp, gear.len()));

    let mut supports = ctx.greedy_supports(progress)?;
    let after_supports = ctx.snapshot()?;

    if p.objective == Objective::Ambos {
        // Razão dano de mapa / dano no pinnacle e a vida do monstro de mapa.
        pob.apply_profile(&bench::mapping())?;
        let m = ctx.snapshot()?;
        pob.apply_profile(&bench::pinnacle())?;
        let pin = ctx.snapshot()?;
        let get = |r: &Row, k: &str| r.clear.as_ref().and_then(|c| c.get(k)).copied().unwrap_or(0.0);
        let ratio = if pin.dps > 0.0 && m.dps > 0.0 { m.dps / pin.dps } else { 1.0 };
        ctx.scorer.mapping = Some((ratio, get(&m, "Clear_monster_life"), get(&m, "Clear_enemy_level")));
    }

    // --- Árvore (feixe)
    pob.opt_mark_base()?;
    if p.objective.uses_clear() {
        pob.opt_clear_base()?;
    }
    let root = pob.opt_set_tree(&[], &[])?;
    ctx.obj0 = ctx.scorer.full(&root.stats);
    ctx.points0 = root.points;
    let start_state = State { obj: ctx.obj0, points: root.points, ..State::default() };
    let best = ctx.grow(start_state, p.beam, &BTreeSet::new(), Some(progress))?;
    pob.opt_set_tree(&best.targets, &best.paths)?;
    pob.recalc()?;
    let after_tree = ctx.snapshot()?;

    // --- Suportes de novo, com a árvore
    let mut resupported = false;
    if p.resupport && p.max_supports > 0 {
        let old_value = ctx.scorer.full(&after_tree);
        pob.opt_clear_supports()?;
        let again = ctx.greedy_supports(&mut |_| {})?;
        let value = ctx.scorer.full(&ctx.snapshot()?);
        let names = |v: &[SupportStep]| v.iter().map(|s| s.name.clone()).collect::<BTreeSet<_>>();
        if value > old_value * (1.0 + 1e-6) && names(&again) != names(&supports) {
            progress(&format!("suportes depois da árvore (objetivo {old_value:.0} -> {value:.0}): {}", again.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")));
            supports = again;
            resupported = true;
        } else {
            pob.opt_clear_supports()?;
            for s in &supports {
                pob.opt_add_support(&s.name)?;
            }
        }
        if p.objective.uses_clear() {
            pob.opt_clear_base()?;
        }
    }

    // --- Trocas
    let (mut best, swaps) = ctx.swap(best, progress)?;
    for (i, s) in best.steps.iter_mut().enumerate() {
        s.step = i + 1;
    }
    let fin = pob.opt_set_tree(&best.targets, &best.paths)?;

    // --- Atributos
    let (attribute_nodes, gear_attribute, reqs_ok) = ctx.attributes(attribute, &mut gear)?;
    if !reqs_ok {
        progress("aviso: requisitos de atributo não atendidos");
    }

    if p.objective == Objective::Clear {
        pob.apply_profile(&bench::pinnacle())?;
    }
    pob.recalc()?;
    let end = pob.opt_snapshot()?;
    let code = pob.export_code()?;
    let info = pob.info()?;
    // Benchmark final (reconfigura a build: por isso depois de exportar).
    let raw = pob.bench(&[bench::pinnacle(), bench::mapping()])?;
    let mut one = vec![BenchBuild::from_raw(&format!("{}/{} {}", info.class, info.ascend, p.skill), raw)];
    bench::rank(&mut one);
    let bb = one.remove(0);
    let value = bench_value(p.objective, &bb);
    let meets = bb.primary().is_some_and(|m| m.ehp >= p.ehp_min && m.min_max_hit >= p.min_hit);
    let evals = ctx.support_evals + ctx.tree_evals;
    Ok(OptResult {
        params: p.clone(),
        attribute,
        attribute_nodes,
        gear_attribute,
        reqs_ok,
        gear,
        supports,
        resupported,
        tree: best.steps,
        swaps,
        points: fin.points,
        points_budget: passive_points(p.level),
        asc_points: fin.asc_points,
        start,
        after_supports,
        after_tree,
        end,
        support_evals: ctx.support_evals,
        tree_evals: ctx.tree_evals,
        tree_states: ctx.tree_states,
        eval_ms: if evals > 0 { ctx.eval_time * 1000.0 / evals as f64 } else { 0.0 },
        secs: t0.elapsed().as_secs_f64(),
        capped: ctx.capped,
        code,
        bench: bb,
        value,
        meets,
    })
}

// ---------------------------------------------------------------------------------------------
// Lote: um trabalhador (processo com o próprio PoB) recebe pedidos e responde registros.

/// Pedido a um trabalhador.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Work {
    /// Ascendências e gemas de habilidade do PoB.
    List,
    /// A habilidade causa dano calculável com o equipamento-modelo?
    Probe { skill: String, level: u32 },
    Opt { key: String, params: Box<OptParams> },
}

/// Resultado de uma combinação, uma linha de `resultados.jsonl`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub key: String,
    pub class: String,
    pub ascend: String,
    pub level: u32,
    pub skill: String,
    /// `ok`, `sem_dano` ou `erro`.
    pub status: String,
    pub error: Option<String>,
    pub dps: f64,
    pub ehp: f64,
    pub maxhit: f64,
    pub move_pct: f64,
    /// Mapas por hora estimados.
    pub clear: f64,
    pub reqs_ok: bool,
    pub meets: bool,
    pub secs: f64,
    pub evals: usize,
    pub supports: Vec<String>,
    pub notables: Vec<String>,
    pub code: String,
}

impl Record {
    fn blank(key: &str, p: &OptParams) -> Record {
        Record { key: key.into(), class: p.class.clone(), ascend: p.ascend.clone(), level: p.level, skill: p.skill.clone(), ..Record::default() }
    }

    pub fn failed(key: &str, p: &OptParams, error: String) -> Record {
        Record { status: "erro".into(), error: Some(error), ..Record::blank(key, p) }
    }

    pub fn from_result(key: &str, r: &OptResult) -> Record {
        let m = r.bench.primary();
        let get = |f: &dyn Fn(&bench::Metrics) -> f64| m.map_or(0.0, f);
        let dps = get(&|m| m.dps);
        Record {
            status: if dps > 0.0 { "ok" } else { "sem_dano" }.into(),
            dps,
            ehp: get(&|m| m.ehp),
            maxhit: get(&|m| m.min_max_hit),
            move_pct: get(&|m| m.move_pct),
            clear: r.bench.clear.as_ref().map_or(0.0, |c| c.value),
            reqs_ok: r.reqs_ok,
            meets: r.meets,
            secs: r.secs,
            evals: r.support_evals + r.tree_evals,
            supports: r.supports.iter().map(|s| s.name.clone()).collect(),
            notables: r.tree.iter().filter(|s| s.kind != "Normal").map(|s| s.name.clone()).collect(),
            code: r.code.clone(),
            ..Record::blank(key, &r.params)
        }
    }

    /// Atende às restrições e aos requisitos de atributo.
    pub fn valid(&self) -> bool {
        self.meets && self.reqs_ok
    }
}

/// DPS no pinnacle só com a gema e o equipamento-modelo.
pub fn probe(pob: &Pob, skill: &str, level: u32) -> Result<f64> {
    pob.new_build("Witch", "", level)?;
    pob.add_skill(&[skill.to_string()], None)?;
    pob.set_attribute_pref()?;
    pob.budget_gear([0.0; 3])?;
    pob.apply_profile(&bench::pinnacle())?;
    Ok(pob.opt_snapshot()?.dps)
}

/// Atende um pedido; erros viram resposta (o trabalhador continua vivo).
pub fn handle_work(pob: &Pob, work: &Work) -> serde_json::Value {
    let v = match work {
        Work::List => match pob.opt_ascendancies().and_then(|a| Ok((a, pob.opt_skill_gems()?))) {
            Ok((ascendancies, skills)) => serde_json::json!({"ascendancies": ascendancies, "skills": skills}),
            Err(e) => serde_json::json!({"error": format!("{e:#}")}),
        },
        Work::Probe { skill, level } => match probe(pob, skill, *level) {
            Ok(dps) => serde_json::json!({"dps": dps}),
            Err(e) => serde_json::json!({"dps": 0.0, "error": format!("{e:#}")}),
        },
        Work::Opt { key, params } => {
            let rec = match optimize(pob, params, &mut |_| {}) {
                Ok(r) => Record::from_result(key, &r),
                Err(e) => Record::failed(key, params, format!("{e:#}")),
            };
            serde_json::to_value(rec).unwrap_or_default()
        }
    };
    pob.gc();
    v
}

/// Ordena os registros `ok` pelo objetivo (válidos primeiro). Devolve (nota, índice).
/// `forca` e `ambos` usam percentis do conjunto (5 ou mais), como o `bench`.
pub fn rank_records(recs: &[Record], objective: Objective) -> Vec<(f64, usize)> {
    let idx: Vec<usize> = (0..recs.len()).filter(|i| recs[*i].status == "ok").collect();
    let col = |f: &dyn Fn(&Record) -> f64| -> Vec<f64> { idx.iter().map(|i| f(&recs[*i])).collect() };
    let cols = [col(&|r| r.dps), col(&|r| r.ehp), col(&|r| r.maxhit), col(&|r| r.move_pct.max(0.0)), col(&|r| r.clear)];
    let halves = [bench::REF_DPS, bench::REF_EHP, bench::REF_MIN_HIT, bench::REF_MOVE, bench::REF_CLEAR];
    let pct = |c: usize, v: f64| if idx.len() >= bench::MIN_SET { bench::percentile(&cols[c], v) } else { bench::reference(v, halves[c]) };
    let mut out: Vec<(f64, usize)> = idx
        .iter()
        .map(|&i| {
            let r = &recs[i];
            let force = || bench::combine(pct(0, r.dps), pct(1, r.ehp), pct(2, r.maxhit), pct(3, r.move_pct.max(0.0))).0;
            let v = match objective {
                Objective::Dps => r.dps,
                Objective::Clear => r.clear,
                Objective::Forca => force(),
                Objective::Ambos => (force().max(0.0) * pct(4, r.clear)).sqrt(),
            };
            (v, i)
        })
        .collect();
    out.sort_by(|a, b| recs[b.1].valid().cmp(&recs[a.1].valid()).then(b.0.total_cmp(&a.0)).then_with(|| recs[a.1].key.cmp(&recs[b.1].key)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(key: &str, dps: f64, ehp: f64, meets: bool) -> Record {
        Record { key: key.into(), status: "ok".into(), dps, ehp, maxhit: ehp / 4.0, clear: 1.0, meets, reqs_ok: true, ..Record::default() }
    }

    #[test]
    fn ranking_poe_os_validos_primeiro() {
        let mut r = vec![rec("a", 10.0, 1000.0, false), rec("b", 5.0, 1000.0, true), rec("c", 7.0, 1000.0, true)];
        r.push(Record { key: "d".into(), status: "erro".into(), ..Record::default() });
        let order: Vec<&str> = rank_records(&r, Objective::Dps).iter().map(|(_, i)| r[*i].key.as_str()).collect();
        assert_eq!(order, ["c", "b", "a"]);
    }

    #[test]
    fn restricao_penaliza_e_objetivos_tem_nome() {
        for n in ["dps", "forca", "clear", "ambos"] {
            assert_eq!(Objective::parse(n).unwrap().name(), n);
        }
        assert!(Objective::parse("x").is_err());
        let s = Scorer { objective: Objective::Dps, ehp_min: 1000.0, min_hit: 0.0, mapping: None };
        let r = Row { dps: 100.0, ..Row::default() };
        assert_eq!(s.value(&r, 500.0, 0.0), 25.0);
        assert_eq!(s.value(&r, 2000.0, 0.0), 100.0);
    }

    #[test]
    fn chave_muda_com_os_parametros() {
        let mut p = OptParams::default();
        let a = p.key("v0.27.0");
        p.rapido();
        assert_ne!(a, p.key("v0.27.0"));
    }
}

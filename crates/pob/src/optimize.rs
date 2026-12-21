//! Otimizador de build (protótipo): habilidade principal -> suportes -> árvore, com o PoB como avaliador.
//!
//! Tudo determinístico (mesma entrada, mesma saída): candidatos em ordem fixa (nome/id) e empates
//! resolvidos pela ordem. O Lua (`exc.opt_*` em `lua/exc.lua`) só lista e mede; as decisões ficam aqui.
//!
//! Algoritmo:
//! 1. Build vazia `Classe/Ascendência@nível`, gema principal, atributo dos nós de atributo = maior
//!    requisito da gema.
//! 2. Equipamento-modelo "barato" (v1, `exc.budget_gear`): bases do nível, vida e resistências no máximo
//!    (75% com a penalidade de -60%), arma e poucos mods de dano conforme as tags da habilidade.
//! 3. Perfil de inimigo pinnacle (o mesmo do `bench`) sobre a configuração padrão do PoB.
//! 4. Suportes, guloso: mede cada suporte compatível (regra do próprio PoB) e fica com o de maior ganho
//!    de DPS, até `max_supports` ou até nenhum ganhar.
//! 5. Árvore, busca em feixe (largura `beam`): a cada passo, cada estado mede os "pedaços" alcançáveis
//!    (caminho inteiro até um notável/keystone a até `max_dist` nós, ou um nó pequeno vizinho) com a
//!    calculadora rápida do PoB; ganho = ln(objetivo novo / objetivo atual) / pontos do pedaço. Cada estado
//!    gera os `beam` melhores filhos; ficam os `beam` filhos de maior ganho médio por ponto. Termina sem
//!    pontos, sem ganho, ou no limite de avaliações. Resultado = estado final de maior objetivo.
//!    Objetivo = DPS(pinnacle) x pen(EHP/ehp_min) x pen(golpe-mín/min_hit), pen(x) = min(1, x)².
//!    Sem nenhum ganho de objetivo, gasta pontos em vida+ES (ganho por ponto, desempate).
//!    O EHP de um candidato é estimado: EHP do estado x (vida+ES do candidato)/(vida+ES do estado); o EHP
//!    exato é recalculado quando o estado é montado.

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

#[derive(Debug, Clone, Serialize)]
pub struct OptParams {
    pub class: String,
    pub ascend: String,
    pub level: u32,
    pub skill: String,
    pub max_supports: usize,
    pub beam: usize,
    pub max_dist: u32,
    /// EHP mínimo (0 = sem restrição).
    pub ehp_min: f64,
    /// Menor golpe máximo mínimo (0 = sem restrição).
    pub min_hit: f64,
    /// Limite de avaliações da árvore.
    pub max_evals: usize,
    pub gear: bool,
}

impl Default for OptParams {
    fn default() -> Self {
        OptParams {
            class: String::new(),
            ascend: String::new(),
            level: 90,
            skill: String::new(),
            max_supports: 5,
            beam: 3,
            max_dist: 6,
            ehp_min: 0.0,
            min_hit: 0.0,
            max_evals: 20_000,
            gear: true,
        }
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
}

#[derive(Debug, Clone, Deserialize)]
pub struct TreeState {
    pub points: u32,
    pub asc_points: u32,
    pub stats: Row,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TreeCand {
    pub id: u32,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub cost: u32,
    pub asc: bool,
}

impl Pob {
    pub fn apply_profile(&self, p: &bench::ProfileDef) -> Result<()> {
        let arg = self.lua.to_value(&p.to_lua_json()).l()?;
        self.call("apply_profile", arg)
    }

    /// Equipa o equipamento-modelo. Devolve slot -> base.
    pub fn budget_gear(&self) -> Result<BTreeMap<String, String>> {
        let v: mlua::Value = self.call("budget_gear", ())?;
        self.lua.from_value(v).l()
    }

    pub fn set_attribute_pref(&self) -> Result<u32> {
        self.call("set_attribute_pref", ())
    }

    pub fn recalc(&self) -> Result<()> {
        self.call("recalc", ())
    }

    pub fn opt_support_candidates(&self) -> Result<Vec<String>> {
        let v: mlua::Value = self.call("opt_support_candidates", ())?;
        self.lua.from_value(v).l()
    }

    pub fn opt_eval_supports(&self, names: &[String]) -> Result<Vec<Row>> {
        let v: mlua::Value = self.call("opt_eval_supports", names.to_vec())?;
        self.lua.from_value(v).l()
    }

    pub fn opt_add_support(&self, name: &str) -> Result<()> {
        self.call("opt_add_support", name)
    }

    pub fn opt_mark_base(&self) -> Result<()> {
        self.call("opt_mark_base", ())
    }

    pub fn opt_set_tree(&self, targets: &[u32]) -> Result<TreeState> {
        let v: mlua::Value = self.call("opt_set_tree", targets.to_vec())?;
        self.lua.from_value(v).l()
    }

    pub fn opt_tree_candidates(&self, max_dist: u32) -> Result<Vec<TreeCand>> {
        let v: mlua::Value = self.call("opt_tree_candidates", max_dist)?;
        self.lua.from_value(v).l()
    }

    pub fn opt_eval_nodes(&self, ids: &[u32], ehp: bool) -> Result<Vec<Row>> {
        let v: mlua::Value = self.call("opt_eval_nodes", (ids.to_vec(), ehp))?;
        self.lua.from_value(v).l()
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
pub struct OptResult {
    pub params: OptParams,
    pub attribute: u32,
    pub gear: BTreeMap<String, String>,
    pub supports: Vec<SupportStep>,
    pub tree: Vec<TreeStep>,
    pub points: u32,
    pub points_budget: u32,
    pub asc_points: u32,
    pub start: Row,
    pub after_supports: Row,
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
}

fn pen(x: f64, thr: f64) -> f64 {
    if thr <= 0.0 { 1.0 } else { (x / thr).clamp(0.0, 1.0).powi(2) }
}

fn objective(p: &OptParams, dps: f64, ehp: f64, maxhit: f64) -> f64 {
    dps * pen(ehp, p.ehp_min) * pen(maxhit, p.min_hit)
}

#[derive(Debug, Clone)]
struct State {
    /// Alvos na ordem de alocação (cada um traz o próprio caminho).
    targets: Vec<u32>,
    /// Passos com nome, para o relatório.
    steps: Vec<TreeStep>,
    obj: f64,
    points: u32,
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

/// Roda o otimizador no PoB (estado da build é substituído). `progress` recebe linhas de andamento.
pub fn optimize(pob: &Pob, p: &OptParams, progress: &mut dyn FnMut(&str)) -> Result<OptResult> {
    let t0 = Instant::now();
    if p.skill.trim().is_empty() {
        bail!("habilidade principal vazia");
    }
    pob.new_build(&p.class, &p.ascend, p.level)?;
    pob.add_skill(&[p.skill.clone()], None)?;
    let attribute = pob.set_attribute_pref()?;
    let gear = if p.gear { pob.budget_gear()? } else { BTreeMap::new() };
    pob.apply_profile(&bench::pinnacle())?;
    let start = snap_row(pob)?;
    progress(&format!("início: DPS {:.0} EHP {:.0} (equipamento-modelo: {} peças)", start.dps, start.ehp, gear.len()));

    // --- Suportes (guloso)
    let mut supports = Vec::new();
    let mut support_evals = 0usize;
    let mut eval_time = 0.0f64;
    let mut cur = start.dps;
    for _ in 0..p.max_supports {
        let cands = pob.opt_support_candidates()?;
        if cands.is_empty() {
            break;
        }
        let t = Instant::now();
        let rows = pob.opt_eval_supports(&cands)?;
        eval_time += t.elapsed().as_secs_f64();
        support_evals += rows.len();
        // Linhas vêm na ordem dos nomes: `>` estrito mantém o primeiro em empate.
        let mut best: Option<&Row> = None;
        for r in &rows {
            if r.dps > cur * (1.0 + 1e-9) && best.is_none_or(|b| r.dps > b.dps) {
                best = Some(r);
            }
        }
        let Some(b) = best else { break };
        let name = b.name.clone().unwrap_or_default();
        pob.opt_add_support(&name)?;
        let now = snap_row(pob)?;
        progress(&format!("suporte: {name} ({} candidatos) DPS {:.0} -> {:.0}", cands.len(), cur, now.dps));
        supports.push(SupportStep { name, dps_before: cur, dps_after: now.dps, candidates: cands.len() });
        cur = now.dps;
    }
    let after_supports = snap_row(pob)?;

    // --- Árvore (feixe)
    pob.opt_mark_base()?;
    let budget = passive_points(p.level);
    let root = pob.opt_set_tree(&[])?;
    let obj0 = objective(p, root.stats.dps, root.stats.ehp, root.stats.maxhit);
    let points0 = root.points;
    let mut beam = vec![State { targets: vec![], steps: vec![], obj: obj0, points: root.points }];
    let mut finals: Vec<State> = Vec::new();
    let mut tree_evals = 0usize;
    let mut tree_states = 0usize;
    let mut capped = false;
    let mut step = 0usize;
    while !beam.is_empty() {
        step += 1;
        let mut children: Vec<(f64, State)> = Vec::new();
        for st in &beam {
            if tree_evals >= p.max_evals {
                capped = true;
                finals.push(st.clone());
                continue;
            }
            let ts = pob.opt_set_tree(&st.targets)?;
            tree_states += 1;
            let base = &ts.stats;
            let obj = objective(p, base.dps, base.ehp, base.maxhit);
            let mut exact = st.clone();
            exact.obj = obj;
            exact.points = ts.points;
            let cands: Vec<TreeCand> = pob
                .opt_tree_candidates(p.max_dist)?
                .into_iter()
                .filter(|c| if c.asc { ts.asc_points + c.cost <= ASC_POINTS } else { ts.points + c.cost <= budget })
                .collect();
            if cands.is_empty() {
                finals.push(exact);
                continue;
            }
            let ids: Vec<u32> = cands.iter().map(|c| c.id).collect();
            let t = Instant::now();
            let rows = pob.opt_eval_nodes(&ids, false)?;
            eval_time += t.elapsed().as_secs_f64();
            tree_evals += rows.len();
            let by_id: BTreeMap<u32, &TreeCand> = cands.iter().map(|c| (c.id, c)).collect();
            let le0 = (base.life + base.es).max(1.0);
            // (ganho por ponto, id, objetivo estimado, dps, ehp estimado)
            let mut scored: Vec<(f64, u32, f64, f64, f64)> = Vec::new();
            for r in &rows {
                let Some(id) = r.id else { continue };
                let cost = r.cost.unwrap_or(1).max(1) as f64;
                let scale = (r.life + r.es).max(1.0) / le0;
                let (ehp, mh) = (base.ehp * scale, base.maxhit * scale);
                let o = objective(p, r.dps, ehp, mh);
                let mut g = log_gain(o, obj) / cost;
                if g <= 1e-12 {
                    // Sem ganho de objetivo: vida+ES por ponto, com peso mínimo (só desempata o resto dos pontos).
                    let d = scale - 1.0;
                    g = if d > 1e-9 && r.dps >= base.dps * (1.0 - 1e-9) { 1e-6 * d / cost } else { 0.0 };
                }
                if g > 0.0 {
                    scored.push((g, id, o.max(obj), r.dps, ehp));
                }
            }
            scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            if scored.is_empty() {
                finals.push(exact);
                continue;
            }
            for &(_, id, o, dps, ehp) in scored.iter().take(p.beam.max(1)) {
                let c = by_id[&id];
                let mut child = exact.clone();
                child.targets.push(id);
                child.obj = o;
                child.points = if c.asc { exact.points } else { exact.points + c.cost };
                child.steps.push(TreeStep { step, id, name: c.name.clone(), kind: c.kind.clone(), cost: c.cost, dps, ehp, points: child.points, asc: c.asc });
                // Pontos de ascendência contam 1 cada aqui (orçamento separado, mas o ganho médio precisa de denominador).
                let asc_spent: u32 = child.steps.iter().filter(|s| s.asc).map(|s| s.cost).sum();
                let spent = (child.points.saturating_sub(points0) + asc_spent).max(1) as f64;
                children.push((log_gain(o, obj0) / spent, child));
            }
        }
        // Dedup pelo conjunto de alvos; mantém os `beam` de maior ganho médio por ponto (empate: alvos).
        children.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.targets.cmp(&b.1.targets)));
        let mut seen: BTreeSet<Vec<u32>> = BTreeSet::new();
        let mut next = Vec::new();
        for (_, c) in children {
            let mut key = c.targets.clone();
            key.sort_unstable();
            if seen.insert(key) {
                next.push(c);
                if next.len() >= p.beam.max(1) {
                    break;
                }
            }
        }
        if let Some(b) = next.first() {
            if let Some(s) = b.steps.last() {
                progress(&format!(
                    "passo {step}: {} ({} {}, +{} pts) DPS {:.0} EHP~{:.0} | {} pts | {} avaliações",
                    s.name, s.kind, s.id, s.cost, s.dps, s.ehp, b.points, tree_evals
                ));
            }
        }
        beam = next;
    }
    finals.sort_by(|a, b| b.obj.total_cmp(&a.obj).then_with(|| a.targets.cmp(&b.targets)));
    let best = finals.into_iter().next().unwrap_or(State { targets: vec![], steps: vec![], obj: obj0, points: points0 });
    let fin = pob.opt_set_tree(&best.targets)?;
    pob.recalc()?;
    let end = snap_row(pob)?;
    let code = pob.export_code()?;
    let info = pob.info()?;
    // Benchmark final (reconfigura a build: por isso depois de exportar).
    let raw = pob.bench(&[bench::pinnacle(), bench::mapping()])?;
    let mut bb = BenchBuild::from_raw(&format!("{}/{} {}", info.class, info.ascend, p.skill), raw);
    let mut one = vec![bb.clone()];
    bench::rank(&mut one);
    bb = one.remove(0);
    let evals = support_evals + tree_evals;
    Ok(OptResult {
        params: p.clone(),
        attribute,
        gear,
        supports,
        tree: best.steps,
        points: fin.points,
        points_budget: budget,
        asc_points: fin.asc_points,
        start,
        after_supports,
        end,
        support_evals,
        tree_evals,
        tree_states,
        eval_ms: if evals > 0 { eval_time * 1000.0 / evals as f64 } else { 0.0 },
        secs: t0.elapsed().as_secs_f64(),
        capped,
        code,
        bench: bb,
    })
}

/// Números da build calculada (cálculo completo do PoB).
fn snap_row(pob: &Pob) -> Result<Row> {
    let s = pob.stats()?;
    let g = |k: &str| s.get(k).copied().unwrap_or(0.0);
    let m = bench::Metrics::from_stats(&s);
    Ok(Row { name: None, id: None, cost: None, dps: g("CombinedDPS").max(g("TotalDPS")).max(m.minion_dps), ehp: g("TotalEHP"), life: g("Life"), es: g("EnergyShield"), maxhit: m.min_max_hit })
}

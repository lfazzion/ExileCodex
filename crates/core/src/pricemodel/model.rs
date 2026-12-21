//! Preditor: vizinhos mais próximos (kNN) dentro da mesma classe, com pesos aprendidos por stat,
//! mediana robusta em log-preço e confiança. Também a validação leave-one-out.

use std::collections::HashMap;

use serde::Serialize;

use super::store::Inner;
use super::{Prediction, Query};

/// Custo de um stat que só um dos lados tem (peso cheio) vs. valores diferentes (fração do peso).
const BASE_PENALTY: f32 = 0.08;
const CORRUPT_PENALTY: f32 = 0.15;
const ILVL_PENALTY: f32 = 0.04;
/// Anúncio de outro tipo (compra instantânea x sussurro) que o da consulta: serve, mas conta menos.
const LISTING_TYPE_PENALTY: f32 = 0.12;
/// Ids de stats nunca vistos nos dados (não casam com ninguém).
const UNSEEN: u32 = u32::MAX;

#[derive(Clone, Copy)]
pub struct StatInfo {
    /// Escala de valor (faixa p10-p90 dentro da classe).
    pub scale: f32,
    /// Peso do stat na distância: quanto a presença dele mexe no preço.
    pub w: f32,
    /// Quanto a diferença de valor conta (correlação valor x preço quando presente).
    pub vf: f32,
}

const DEFAULT_INFO: StatInfo = StatInfo { scale: 1.0, w: 0.5, vf: 0.3 };

pub struct ClassModel {
    /// Quantos registros existiam quando foi construído (para decidir quando refazer).
    pub built_n: usize,
    info: Vec<StatInfo>,
}

impl ClassModel {
    fn info(&self, s: u32) -> StatInfo {
        self.info.get(s as usize).copied().unwrap_or(DEFAULT_INFO)
    }
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let x = p * (sorted.len() - 1) as f32;
    let (lo, hi) = (x.floor() as usize, x.ceil() as usize);
    sorted[lo] + (sorted[hi] - sorted[lo]) * (x - lo as f32)
}

fn median_f(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    percentile(v, 0.5)
}

/// Consulta com ids internados.
pub struct QInt {
    class: u32,
    base: Option<u32>,
    ilvl: u16,
    corrupted: bool,
    instant: Option<bool>,
    stats: Vec<(u32, f32)>,
}

/// Quantil ponderado (já ordenado por valor).
fn wquantile(items: &[(f32, f32)], q: f32) -> f32 {
    let total: f32 = items.iter().map(|x| x.1).sum();
    let target = q * total;
    let mut cum = 0.0;
    for (i, &(v, w)) in items.iter().enumerate() {
        cum += w;
        if cum >= target {
            // interpola com o anterior pela metade do peso, para suavizar saltos
            if i > 0 && cum - w * 0.5 > target {
                let prev = items[i - 1].0;
                return (prev + v) / 2.0;
            }
            return v;
        }
    }
    items.last().map_or(0.0, |x| x.0)
}

fn insert_top(v: &mut Vec<(f32, u32)>, k: usize, d: f32, ix: u32) {
    if v.len() == k && d >= v[k - 1].0 {
        return;
    }
    let pos = v.partition_point(|x| x.0 <= d);
    v.insert(pos, (d, ix));
    if v.len() > k {
        v.pop();
    }
}

impl Inner {
    /// (Re)constrói o modelo da classe se for novo ou se os dados cresceram mais de 10%.
    pub fn ensure_model(&mut self, class: u32) {
        let n = self.by_class.get(&class).map_or(0, Vec::len);
        let stale = match self.models.get(&class) {
            None => true,
            Some(m) => n > m.built_n + m.built_n / 10 + 20,
        };
        if stale && n > 0 {
            let m = self.build_model(class);
            self.models.insert(class, m);
        }
    }

    fn build_model(&self, class: u32) -> ClassModel {
        let idxs = &self.by_class[&class];
        // Só preços utilizáveis e sem suspeita de isca: eles distorceriam média e correlações.
        let good: Vec<&super::data::Rec> = idxs
            .iter()
            .map(|&i| &self.recs[i as usize])
            .filter(|r| r.usable() && !r.suspect())
            .collect();
        let n = good.len();
        let mut info = vec![DEFAULT_INFO; self.names.len()];
        if n < 8 {
            return ClassModel { built_n: idxs.len(), info };
        }
        let lps: Vec<f32> = good.iter().map(|r| r.div.max(1e-4).ln()).collect();
        let mean = lps.iter().sum::<f32>() / n as f32;
        let var = lps.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n as f32;
        let sd = var.sqrt().max(1e-3);
        let mut per: HashMap<u32, Vec<(f32, f32)>> = HashMap::new();
        for (r, &lp) in good.iter().zip(&lps) {
            for &(s, v, _) in r.stats.iter() {
                per.entry(s).or_default().push((v, lp));
            }
        }
        for (s, mut vl) in per {
            let n1 = vl.len();
            let mut vals: Vec<f32> = vl.iter().map(|x| x.0).collect();
            vals.sort_by(|a, b| a.total_cmp(b));
            let p50 = percentile(&vals, 0.5);
            let scale = if n1 >= 5 {
                (percentile(&vals, 0.9) - percentile(&vals, 0.1)).max(0.15 * p50.abs().max(1e-3)).max(1e-3)
            } else {
                (0.5 * p50.abs()).max(1.0)
            };
            let s1: f32 = vl.iter().map(|x| x.1).sum();
            let n0 = n - n1;
            let w = if n1 >= 5 && n0 >= 5 {
                let m1 = s1 / n1 as f32;
                let m0 = (mean * n as f32 - s1) / n0 as f32;
                let d = (m1 - m0).abs() / sd * (n1 as f32 / (n1 as f32 + 10.0));
                0.25 + d.min(1.5)
            } else {
                0.5
            };
            let vf = if n1 >= 10 {
                let mv = vl.iter().map(|x| x.0).sum::<f32>() / n1 as f32;
                let (mut sxy, mut sxx, mut syy) = (0.0f32, 0.0f32, 0.0f32);
                for &(x, y) in &vl {
                    sxy += (x - mv) * (y - s1 / n1 as f32);
                    sxx += (x - mv).powi(2);
                    syy += (y - s1 / n1 as f32).powi(2);
                }
                if sxx > 1e-9 && syy > 1e-9 { 0.1 + 0.6 * (sxy / (sxx * syy).sqrt()).abs() } else { 0.1 }
            } else {
                0.3
            };
            vl.clear();
            if let Some(slot) = info.get_mut(s as usize) {
                *slot = StatInfo { scale, w, vf };
            }
        }
        ClassModel { built_n: idxs.len(), info }
    }

    fn intern_query(&self, q: &Query) -> Option<QInt> {
        let class = self.names.get(&q.class)?;
        let mut unseen = 0u32;
        let mut stats: Vec<(u32, f32)> = q
            .stats
            .iter()
            .map(|(id, v)| match self.names.get(id) {
                Some(i) => (i, *v as f32),
                None => {
                    unseen += 1;
                    (UNSEEN - unseen, *v as f32)
                }
            })
            .collect();
        stats.sort_by_key(|x| x.0);
        stats.dedup_by_key(|x| x.0);
        Some(QInt {
            class,
            base: q.base.as_deref().and_then(|b| self.names.get(b)),
            ilvl: q.ilvl.unwrap_or(0),
            corrupted: q.corrupted,
            instant: q.instant,
            stats,
        })
    }

    fn dist(&self, m: &ClassModel, q: &QInt, r: &super::data::Rec) -> f32 {
        let (mut cost, mut wsum) = (0f32, 0f32);
        let (mut i, mut j) = (0usize, 0usize);
        let rs = &r.stats;
        loop {
            let ord = match (q.stats.get(i), rs.get(j)) {
                (Some(a), Some(b)) => a.0.cmp(&b.0),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => break,
            };
            match ord {
                std::cmp::Ordering::Equal => {
                    let inf = m.info(q.stats[i].0);
                    wsum += inf.w;
                    cost += inf.w * inf.vf * ((q.stats[i].1 - rs[j].1).abs() / inf.scale).min(1.0);
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => {
                    let w = m.info(q.stats[i].0).w;
                    wsum += w;
                    cost += w;
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    let w = m.info(rs[j].0).w;
                    wsum += w;
                    cost += w;
                    j += 1;
                }
            }
        }
        let mut d = if wsum > 0.0 { cost / wsum } else { 0.0 };
        if q.base.is_some_and(|b| b != r.base) {
            d += BASE_PENALTY;
        }
        if q.corrupted != r.corrupted() {
            d += CORRUPT_PENALTY;
        }
        if q.instant.is_some_and(|i| i != r.instant()) {
            d += LISTING_TYPE_PENALTY;
        }
        if q.ilvl > 0 && r.ilvl > 0 {
            d += ILVL_PENALTY * ((q.ilvl as f32 - r.ilvl as f32).abs() / 20.0).min(1.0);
        }
        d
    }

    /// Previsão para uma consulta; `excl` = (índice, vendedor) a ignorar (validação leave-one-out).
    pub fn predict_core(&self, q: &QInt, excl: Option<(u32, u32)>, now: u32) -> Option<Prediction> {
        let m = self.models.get(&q.class)?;
        let idxs = self.by_class.get(&q.class)?;
        let k = self.params.k.max(3);
        let (mut good, mut fixers): (Vec<(f32, u32)>, Vec<(f32, u32)>) = (Vec::new(), Vec::new());
        for &ix in idxs {
            let r = &self.recs[ix as usize];
            if !r.usable() {
                continue;
            }
            if let Some((ei, es)) = excl {
                if ix == ei || (es != 0 && r.seller == es) {
                    continue;
                }
            }
            let d = self.dist(m, q, r);
            if r.suspect() { insert_top(&mut fixers, k, d, ix) } else { insert_top(&mut good, k, d, ix) }
        }
        // Muitos anúncios a "1 unidade" perto do item são iscas de preço: descarta, se sobrar gente.
        let need = (k / 3).max(self.params.min_neighbors);
        let mut dropped = 0usize;
        let chosen: Vec<(f32, u32)> = if good.len() >= need {
            dropped = fixers.iter().filter(|f| good.last().is_none_or(|g| f.0 < g.0)).count();
            good
        } else {
            let mut all = good;
            for f in fixers {
                insert_top(&mut all, k, f.0, f.1);
            }
            all
        };
        if chosen.len() < self.params.min_neighbors {
            return None;
        }
        let h = chosen.last()?.0.max(0.08);
        let mut items: Vec<(f32, f32, f32)> = chosen
            .iter()
            .map(|&(d, ix)| {
                let r = &self.recs[ix as usize];
                let age = now.saturating_sub(r.ts) as f32 / 86_400.0;
                let decay = 0.5f32.powf(age / self.params.half_life_days).max(0.1);
                (r.div.max(1e-4).ln(), (-(d * d) / (2.0 * h * h)).exp() * decay, d)
            })
            .collect();
        items.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Os 10% mais baratos costumam ser iscas ou erros de preço.
        if items.len() >= 10 {
            items.drain(..items.len() / 10);
        }
        if items.len() < self.params.min_neighbors {
            return None;
        }
        let dmean = items.iter().map(|x| x.2 * x.1).sum::<f32>() / items.iter().map(|x| x.1).sum::<f32>();
        if dmean > 0.8 {
            return None;
        }
        let lw: Vec<(f32, f32)> = items.iter().map(|x| (x.0, x.1)).collect();
        let (lp, l25, l75) = (wquantile(&lw, 0.5), wquantile(&lw, 0.25), wquantile(&lw, 0.75));
        let sigma = (l75 - l25) / 1.349;
        let close = items.iter().filter(|x| x.2 <= 0.5).count() as f32;
        let c_n = (close / (0.6 * k as f32)).min(1.0);
        let c_d = (-dmean / 0.3).exp();
        let c_s = (-sigma / 0.9).exp();
        let conf = (c_n * c_d * c_s).cbrt();
        let cls = self.names.name(q.class);
        let mut basis = format!(
            "{} vizinhos de {} anúncios ({cls}); distância média {dmean:.2}, dispersão {sigma:.2}",
            items.len(),
            idxs.len()
        );
        if dropped > 0 {
            basis.push_str(&format!("; {dropped} isca(s) de 1 unidade descartada(s)"));
        }
        Some(Prediction {
            divine: lp.exp() as f64,
            low: l25.exp() as f64,
            high: l75.exp() as f64,
            confidence: conf,
            neighbors: items.len(),
            basis,
        })
    }

    pub fn predict_query(&mut self, q: &Query, now: u32) -> Option<Prediction> {
        let qi = self.intern_query(q)?;
        self.ensure_model(qi.class);
        self.predict_core(&qi, None, now)
    }

    /// Leave-one-out por classe. `max_per_class`: no máximo tantos registros avaliados por classe.
    pub fn backtest(&mut self, max_per_class: usize, now: u32) -> Report {
        let mut classes: Vec<u32> = self.by_class.keys().copied().collect();
        classes.sort_by_key(|c| self.names.name(*c).to_string());
        let mut all: Vec<(f32, f32)> = Vec::new();
        let (mut all_eval, mut all_rec) = (0usize, 0usize);
        let mut out = Vec::new();
        for c in classes {
            self.ensure_model(c);
            let idxs = &self.by_class[&c];
            let cand: Vec<u32> = idxs
                .iter()
                .copied()
                .filter(|&i| {
                    let r = &self.recs[i as usize];
                    r.usable() && !r.suspect()
                })
                .collect();
            let step = (cand.len() / max_per_class.max(1)).max(1);
            let mut samples: Vec<(f32, f32)> = Vec::new(); // (confiança, |erro log|)
            let mut evaluated = 0;
            for &ix in cand.iter().step_by(step) {
                evaluated += 1;
                let r = &self.recs[ix as usize];
                let q = QInt {
                    class: c,
                    base: Some(r.base),
                    ilvl: r.ilvl,
                    corrupted: r.corrupted(),
                    instant: Some(r.instant()),
                    stats: r.stats.iter().map(|x| (x.0, x.1)).collect(),
                };
                if let Some(p) = self.predict_core(&q, Some((ix, r.seller)), now) {
                    let err = (p.divine.max(1e-6).ln() - (r.div.max(1e-4) as f64).ln()).abs() as f32;
                    samples.push((p.confidence, err));
                }
            }
            all_eval += evaluated;
            all_rec += idxs.len();
            all.extend(samples.iter().copied());
            out.push(class_report(self.names.name(c), idxs.len(), evaluated, &samples));
        }
        out.push(class_report("*", all_rec, all_eval, &all));
        Report { league: self.league.clone(), total_records: self.recs.len(), classes: out }
    }
}


const THRESHOLDS: [f32; 7] = [0.0, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
const LN2: f32 = 0.693_147_2;

fn class_report(class: &str, records: usize, evaluated: usize, s: &[(f32, f32)]) -> ClassReport {
    let stat = |min: f32| {
        let mut errs: Vec<f32> = s.iter().filter(|x| x.0 >= min).map(|x| x.1).collect();
        let n = errs.len();
        let w2 = errs.iter().filter(|&&e| e <= LN2).count();
        let med = median_f(&mut errs);
        (n, med, if n > 0 { w2 as f32 / n as f32 } else { 0.0 })
    };
    let (n, med, w2) = stat(0.0);
    ClassReport {
        class: class.to_string(),
        records,
        evaluated,
        predicted: n,
        median_abs_log_err: med,
        within_2x: w2,
        buckets: THRESHOLDS
            .iter()
            .map(|&t| {
                let (n, med, w2) = stat(t);
                ConfBucket { min_conf: t, n, median_abs_log_err: med, within_2x: w2 }
            })
            .collect(),
    }
}

/// Resultado para predições com confiança >= `min_conf` (cumulativo).
#[derive(Debug, Clone, Serialize)]
pub struct ConfBucket {
    pub min_conf: f32,
    pub n: usize,
    /// Mediana de |ln(previsto/anunciado)|: 0,69 = erro típico de 2x.
    pub median_abs_log_err: f32,
    /// Fração das previsões a menos de 2x do preço anunciado.
    pub within_2x: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClassReport {
    pub class: String,
    pub records: usize,
    pub evaluated: usize,
    /// Quantos tiveram previsão (cobertura = predicted / evaluated).
    pub predicted: usize,
    pub median_abs_log_err: f32,
    pub within_2x: f32,
    pub buckets: Vec<ConfBucket>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub league: String,
    pub total_records: usize,
    /// Uma entrada por classe, mais `"*"` com tudo junto.
    pub classes: Vec<ClassReport>,
}

impl Report {
    pub fn class(&self, name: &str) -> Option<&ClassReport> {
        self.classes.iter().find(|c| c.class == name)
    }

    /// Menor confiança a partir da qual `>= target` (ex.: 0,8) das previsões ficam a menos de 2x,
    /// com pelo menos `min_n` amostras. `None` se nenhuma faixa atinge a meta.
    pub fn min_confidence(&self, class: &str, target_within_2x: f32, min_n: usize) -> Option<f32> {
        let c = self.class(class)?;
        c.buckets.iter().find(|b| b.n >= min_n && b.within_2x >= target_within_2x).map(|b| b.min_conf)
    }

    /// Texto curto para o terminal.
    pub fn summary(&self) -> String {
        let mut s = format!("{}: {} anúncios\n", self.league, self.total_records);
        for c in &self.classes {
            let cov = if c.evaluated > 0 { 100.0 * c.predicted as f32 / c.evaluated as f32 } else { 0.0 };
            s.push_str(&format!(
                "{:<18} {:>6} reg, cobertura {:>3.0}%, erro mediano {:.2} (x{:.2}), <2x {:>3.0}%",
                c.class,
                c.records,
                cov,
                c.median_abs_log_err,
                c.median_abs_log_err.exp(),
                100.0 * c.within_2x
            ));
            if let Some(b) = c.buckets.iter().find(|b| b.min_conf >= 0.5 && b.n > 0) {
                s.push_str(&format!(" | conf>={:.1}: n={} <2x {:.0}%", b.min_conf, b.n, 100.0 * b.within_2x));
            }
            s.push('\n');
        }
        s
    }
}

/// Um stat visto numa classe: quantas vezes, quanto pesa no preço (aprendido) e valor mediano.
#[derive(Debug, Clone, Serialize)]
pub struct ClassStat {
    /// `explicit.stat_N`
    pub id: String,
    pub n: usize,
    /// Peso aprendido (maior = mexe mais no preço).
    pub weight: f32,
    pub median: f32,
}

/// Resumo de uma classe para decidir onde coletar mais dados.
#[derive(Debug, Clone, Serialize)]
pub struct ClassOverview {
    pub class: String,
    pub records: usize,
    /// Mediana e p90 do preço anunciado (divine) dos registros utilizáveis e sem isca.
    pub median_div: f64,
    pub p90_div: f64,
    /// Bases mais comuns: (base, registros).
    pub bases: Vec<(String, usize)>,
}

impl Inner {
    /// Cópia só-leitura para validar sem segurar o trava do armazém (sem arquivo, sem modelos).
    pub fn snapshot(&self) -> Inner {
        Inner {
            league: self.league.clone(),
            path: None,
            params: self.params.clone(),
            rates: self.rates.clone(),
            names: self.names.clone(),
            recs: self.recs.clone(),
            ids: std::collections::HashSet::new(),
            by_class: self.by_class.clone(),
            base_class: self.base_class.clone(),
            models: HashMap::new(),
            file: None,
        }
    }

    pub fn class_overview(&self) -> Vec<ClassOverview> {
        let mut out = Vec::new();
        for (&c, idxs) in &self.by_class {
            let mut divs: Vec<f32> = Vec::new();
            let mut bases: HashMap<u32, usize> = HashMap::new();
            for &i in idxs {
                let r = &self.recs[i as usize];
                *bases.entry(r.base).or_default() += 1;
                if r.usable() && !r.suspect() {
                    divs.push(r.div);
                }
            }
            divs.sort_by(|a, b| a.total_cmp(b));
            let mut bl: Vec<(String, usize)> = bases.into_iter().map(|(b, n)| (self.names.name(b).to_string(), n)).collect();
            bl.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            bl.truncate(8);
            out.push(ClassOverview {
                class: self.names.name(c).to_string(),
                records: idxs.len(),
                median_div: percentile(&divs, 0.5) as f64,
                p90_div: percentile(&divs, 0.9) as f64,
                bases: bl,
            });
        }
        out.sort_by(|a, b| a.class.cmp(&b.class));
        out
    }

    pub fn class_of_base(&self, base: &str) -> Option<String> {
        let b = self.names.get(base)?;
        self.base_class.get(&b).map(|&c| self.names.name(c).to_string())
    }

    /// Stats da classe com pelo menos `min_n` ocorrências, do mais pesado para o mais leve.
    pub fn class_stats(&mut self, class: &str, min_n: usize) -> Vec<ClassStat> {
        let Some(c) = self.names.get(class) else { return Vec::new() };
        self.ensure_model(c);
        let Some(idxs) = self.by_class.get(&c) else { return Vec::new() };
        let mut per: HashMap<u32, Vec<f32>> = HashMap::new();
        for &i in idxs {
            let r = &self.recs[i as usize];
            if !r.usable() || r.suspect() {
                continue;
            }
            for &(s, v, _) in r.stats.iter() {
                per.entry(s).or_default().push(v);
            }
        }
        let m = self.models.get(&c);
        let mut out: Vec<ClassStat> = per
            .into_iter()
            .filter(|(_, v)| v.len() >= min_n)
            .map(|(s, mut v)| {
                let n = v.len();
                ClassStat {
                    id: self.names.name(s).to_string(),
                    n,
                    weight: m.map_or(DEFAULT_INFO.w, |m| m.info(s).w),
                    median: median_f(&mut v),
                }
            })
            .collect();
        out.sort_by(|a, b| b.weight.total_cmp(&a.weight).then(b.n.cmp(&a.n)).then(a.id.cmp(&b.id)));
        out
    }
}

impl Inner {
    /// Todas as bases vistas e a classe de cada uma.
    pub fn bases(&self) -> Vec<(String, String)> {
        self.base_class.iter().map(|(&b, &c)| (self.names.name(b).to_string(), self.names.name(c).to_string())).collect()
    }
}

//! Porteiro da confiança: o modelo só responde no lugar do trade quando o backtest da classe
//! mostra que, naquela confiança, a maioria das previsões fica a menos de 2x do preço anunciado.
//! Sem limiar para a classe (poucos dados ou meta não atingida), o modelo nunca é confiável.
//! Os limiares ficam em disco para não refazer o backtest a cada abertura.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{Prediction, PriceStore, Report};
use crate::item::Item;
use crate::names::NameMap;
use crate::trade::StatDb;

/// Meta: fração das previsões a menos de 2x do preço anunciado.
pub const TARGET_WITHIN_2X: f32 = 0.70;
/// Mínimo de amostras do backtest numa faixa de confiança para valer como limiar.
pub const MIN_SAMPLES: usize = 200;
/// Refaz o backtest depois de tantos anúncios novos.
pub const RECOMPUTE_EVERY: usize = 500;

/// Resumo do backtest de uma classe, guardado junto do limiar.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ClassGate {
    /// Menor confiança em que a meta é atingida; `None` = nunca confiar.
    pub min_conf: Option<f32>,
    pub records: usize,
    pub evaluated: usize,
    pub predicted: usize,
    pub within_2x: f32,
    pub median_err: f32,
    /// Amostras e acerto (<2x) na faixa do limiar, se houver.
    pub at_n: usize,
    pub at_within_2x: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Gate {
    pub league: String,
    /// Quando foi calculado (s) e com quantos anúncios no armazém.
    pub built_at: u64,
    pub at_records: usize,
    pub classes: BTreeMap<String, ClassGate>,
}

impl Gate {
    /// Limiares a partir de um backtest.
    pub fn from_report(r: &Report, now: u64) -> Gate {
        let mut classes = BTreeMap::new();
        for c in r.classes.iter().filter(|c| c.class != "*") {
            let min_conf = r.min_confidence(&c.class, TARGET_WITHIN_2X, MIN_SAMPLES);
            let at = min_conf.and_then(|m| c.buckets.iter().find(|b| b.min_conf == m));
            classes.insert(
                c.class.clone(),
                ClassGate {
                    min_conf,
                    records: c.records,
                    evaluated: c.evaluated,
                    predicted: c.predicted,
                    within_2x: c.within_2x,
                    median_err: c.median_abs_log_err,
                    at_n: at.map_or(0, |b| b.n),
                    at_within_2x: at.map_or(0.0, |b| b.within_2x),
                },
            );
        }
        Gate { league: r.league.clone(), built_at: now, at_records: r.total_records, classes }
    }

    /// Confiança mínima da classe (`None` = sem limiar).
    pub fn threshold(&self, class: &str) -> Option<f32> {
        self.classes.get(class).and_then(|c| c.min_conf)
    }

    /// O modelo pode responder no lugar do trade? Nunca sem limiar da classe.
    pub fn trusts(&self, class: &str, confidence: f32) -> bool {
        self.threshold(class).is_some_and(|t| confidence >= t)
    }

    /// Já passou tempo/volume para refazer o backtest?
    pub fn stale(&self, records_now: usize) -> bool {
        records_now >= self.at_records + RECOMPUTE_EVERY || (self.built_at == 0 && records_now > 0)
    }

    pub fn path(league: &str) -> PathBuf {
        let mut p = super::data::default_path(league);
        let name = p.file_name().map(|n| n.to_string_lossy().replace("listings_", "model_gate_").replace(".jsonl", ".json"));
        p.set_file_name(name.unwrap_or_else(|| "model_gate.json".into()));
        p
    }

    pub fn load(league: &str) -> Gate {
        std::fs::read(Self::path(league))
            .ok()
            .and_then(|b| serde_json::from_slice::<Gate>(&b).ok())
            .unwrap_or_else(|| Gate { league: league.to_string(), ..Gate::default() })
    }

    pub fn save(&self) {
        let p = Self::path(&self.league);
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
}

/// Tipo de anúncio que um `status` do trade busca: compra instantânea, sussurro ou indiferente.
pub fn instant_of(status: &str) -> Option<bool> {
    match status {
        "securable" => Some(true),
        "online" | "onlineleague" => Some(false),
        _ => None,
    }
}

/// Previsão do modelo para um item e se ela é confiável pelo `Gate`.
#[derive(Debug, Clone)]
pub struct Assessment {
    pub class: String,
    pub pred: Prediction,
    pub trusted: bool,
}

/// Prevê e aplica o porteiro. `None` se o modelo não tem previsão (classe/vizinhos).
pub fn assess(store: &PriceStore, gate: &Gate, item: &Item, names: Option<&NameMap>, stats: &StatDb, status: &str) -> Option<Assessment> {
    let mut q = super::query_for(item, names, stats)?;
    q.instant = instant_of(status);
    let pred = store.predict_query(&q)?;
    let trusted = gate.trusts(&q.class, pred.confidence);
    Some(Assessment { class: q.class, pred, trusted })
}

/// Recalcula o backtest (sobre uma cópia: não trava o armazém) e grava os limiares.
pub fn recompute(store: &PriceStore, now: u64) -> Gate {
    let report = store.backtest_snapshot(1500);
    let mut g = Gate::from_report(&report, now);
    g.league = store.league();
    g.save();
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricemodel::{ConfBucket, ClassReport};

    fn report(class: &str, within: &[(f32, usize, f32)]) -> Report {
        let buckets = within
            .iter()
            .map(|&(m, n, w)| ConfBucket { min_conf: m, n, median_abs_log_err: 0.3, within_2x: w })
            .collect();
        Report {
            league: "L".into(),
            total_records: 1000,
            classes: vec![ClassReport { class: class.into(), records: 1000, evaluated: 900, predicted: 800, median_abs_log_err: 0.4, within_2x: 0.6, buckets }],
        }
    }

    #[test]
    fn never_trusts_without_threshold() {
        let g = Gate::default();
        assert!(!g.trusts("accessory.ring", 1.0));
        // Backtest sem faixa que atinja a meta: sem limiar, nunca confia.
        let r = report("accessory.ring", &[(0.0, 800, 0.5), (0.5, 300, 0.6), (0.8, 250, 0.69)]);
        let g = Gate::from_report(&r, 1);
        assert_eq!(g.threshold("accessory.ring"), None);
        assert!(!g.trusts("accessory.ring", 0.99));
        // Faixa boa mas com poucas amostras também não vale.
        let r = report("accessory.ring", &[(0.0, 800, 0.5), (0.8, 40, 0.95)]);
        assert_eq!(Gate::from_report(&r, 1).threshold("accessory.ring"), None);
        // Classe desconhecida: nunca.
        let r = report("accessory.ring", &[(0.0, 800, 0.9)]);
        let g = Gate::from_report(&r, 1);
        assert!(!g.trusts("armour.boots", 1.0));
    }

    #[test]
    fn trusts_at_threshold() {
        let r = report("accessory.ring", &[(0.0, 800, 0.5), (0.5, 300, 0.6), (0.7, 220, 0.74)]);
        let g = Gate::from_report(&r, 1);
        assert_eq!(g.threshold("accessory.ring"), Some(0.7));
        assert!(g.trusts("accessory.ring", 0.7));
        assert!(!g.trusts("accessory.ring", 0.69));
        assert_eq!(g.classes["accessory.ring"].at_n, 220);
    }

    #[test]
    fn staleness() {
        let g = Gate { at_records: 1000, built_at: 5, ..Gate::default() };
        assert!(!g.stale(1499));
        assert!(g.stale(1500));
        assert!(Gate::default().stale(10));
        assert!(!Gate::default().stale(0));
    }
}

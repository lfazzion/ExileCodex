//! Preditor local de preço para raros e mágicos, alimentado de forma passiva pelos anúncios que
//! o trade2 já devolve a cada /fetch (nenhuma requisição extra).
//!
//! - **Armazém** (`listings_<liga>.jsonl`): um registro compacto por anúncio (classe, base, ilvl,
//!   mods com id de stat/valor/tier, preço bruto e em divine), sem duplicatas, com teto de tamanho.
//! - **Modelo**: kNN na mesma classe; distância por presença/valor dos stats, com peso por stat
//!   aprendido dos próprios dados; mediana robusta em log-preço e nota de confiança.
//! - **Validação**: `backtest` (leave-one-out) mostra em que confiança o erro é aceitável.
//!
//! Os dados são preços *pedidos* dos mais baratos de cada busca, não vendas: a previsão equivale
//! ao "preço dos anúncios comparáveis", a mesma semântica da mediana do `TradeEstimate`.

mod data;
mod gate;
mod ingest;
mod model;
pub mod seed;
mod store;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

pub use ingest::{parse_listing, parse_value, Parsed};
pub use gate::{Assessment, ClassGate, Gate, assess, instant_of, recompute};
pub use model::{ClassOverview, ClassReport, ClassStat, ConfBucket, Report};

use crate::item::{Item, ModKind, Rarity};
use crate::names::NameMap;
use crate::trade::{self, ListingSink, Rates, StatDb, TradeOpts};
use store::Inner;

/// Parâmetros do armazém e do modelo.
#[derive(Debug, Clone)]
pub struct Params {
    /// Máximo de registros guardados (os mais antigos saem).
    pub cap: usize,
    /// Vizinhos usados na previsão.
    pub k: usize,
    /// Mínimo de vizinhos válidos para prever.
    pub min_neighbors: usize,
    /// Meia-vida do peso de um anúncio (os preços de uma liga mudam rápido).
    pub half_life_days: f32,
}

impl Default for Params {
    fn default() -> Self {
        Params { cap: 200_000, k: 15, min_neighbors: 5, half_life_days: 10.0 }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Prediction {
    /// Preço previsto (mediana ponderada dos vizinhos), em divine.
    pub divine: f64,
    /// Quartis dos vizinhos.
    pub low: f64,
    pub high: f64,
    /// 0..1: proximidade dos vizinhos, quantidade e dispersão. Só confie acima do limiar que o
    /// `backtest` mostrar como bom para a classe (`Report::min_confidence`).
    pub confidence: f32,
    pub neighbors: usize,
    pub basis: String,
}

/// Consulta já em ids de stat do trade (sem depender de `Item`).
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// Categoria do trade, ex.: `accessory.ring`.
    pub class: String,
    /// Base em inglês, se conhecida.
    pub base: Option<String>,
    pub ilvl: Option<u16>,
    pub corrupted: bool,
    /// Tipo de anúncio buscado: `Some(true)` compra instantânea (`securable`), `Some(false)` sussurro
    /// (`online`), `None` indiferente. Anúncios de outro tipo contam menos na previsão.
    pub instant: Option<bool>,
    /// (`explicit.stat_N`, valor com sinal; médio se houver faixa)
    pub stats: Vec<(String, f64)>,
}

/// Armazém + modelo de uma liga. Barato de clonar (compartilha o estado); seguro entre threads.
#[derive(Clone)]
pub struct PriceStore {
    inner: Arc<Mutex<Inner>>,
}

fn now_s() -> u32 {
    trade::now_secs().min(u32::MAX as u64) as u32
}

impl PriceStore {
    /// Abre (ou cria) `%LOCALAPPDATA%\ExileCodex\cache\listings_<liga>.jsonl`.
    pub fn open(league: &str, rates: Rates) -> Result<PriceStore> {
        Ok(Self::open_at(&data::default_path(league), league, rates, Params::default()))
    }

    pub fn open_at(path: &Path, league: &str, rates: Rates, params: Params) -> PriceStore {
        let mut inner = Inner::new(league, Some(path.to_path_buf()), rates, params);
        inner.load();
        PriceStore { inner: Arc::new(Mutex::new(inner)) }
    }

    /// Sem arquivo (testes).
    pub fn in_memory(league: &str, rates: Rates, params: Params) -> PriceStore {
        PriceStore { inner: Arc::new(Mutex::new(Inner::new(league, None, rates, params))) }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn len(&self) -> usize {
        self.lock().recs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Registros por classe, do maior para o menor.
    pub fn class_counts(&self) -> Vec<(String, usize)> {
        let g = self.lock();
        let mut v: Vec<(String, usize)> = g.by_class.iter().map(|(c, ix)| (g.names.name(*c).to_string(), ix.len())).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }

    /// Novas taxas de câmbio: recalcula o preço em divine de todos os registros.
    pub fn set_rates(&self, rates: Rates) {
        let mut g = self.lock();
        g.rates = rates;
        g.reprice();
    }

    /// Guarda um anúncio (`result[i]` do /fetch). `false` se repetido, sem preço, não raro/mágico
    /// ou de classe indeterminada. `class_hint`: categoria do trade ou classe do item.
    pub fn ingest_listing(&self, class_hint: Option<&str>, raw: &Value) -> bool {
        match parse_listing(raw, class_hint) {
            Some(p) => self.lock().ingest(p, now_s(), true),
            None => false,
        }
    }

    /// Guarda todos os anúncios de uma resposta de /fetch (`{"result": [...]}`). Devolve quantos entraram.
    pub fn ingest_fetch(&self, class_hint: Option<&str>, body: &Value) -> usize {
        body.get("result")
            .and_then(Value::as_array)
            .map_or(0, |a| a.iter().filter(|r| self.ingest_listing(class_hint, r)).count())
    }

    /// Previsão para um item (en ou pt-BR). `None` se não for raro/mágico, se a classe for
    /// desconhecida ou se não houver vizinhos suficientes.
    pub fn predict(&self, item: &Item, names: Option<&NameMap>, stats: &StatDb) -> Option<Prediction> {
        let q = query_for(item, names, stats)?;
        self.predict_query(&q)
    }

    pub fn predict_query(&self, q: &Query) -> Option<Prediction> {
        self.lock().predict_query(q, now_s())
    }

    /// Validação leave-one-out (até 1500 registros por classe).
    pub fn backtest(&self) -> Report {
        self.backtest_with(1500)
    }

    pub fn backtest_with(&self, max_per_class: usize) -> Report {
        self.lock().backtest(max_per_class, now_s())
    }

    pub fn league(&self) -> String {
        self.lock().league.clone()
    }

    /// Backtest sobre uma cópia dos dados: o armazém continua livre para gravar e prever.
    pub fn backtest_snapshot(&self, max_per_class: usize) -> Report {
        let mut snap = self.lock().snapshot();
        snap.backtest(max_per_class, now_s())
    }

    pub fn class_overview(&self) -> Vec<ClassOverview> {
        self.lock().class_overview()
    }

    /// (base, classe) de tudo o que já foi visto.
    pub fn bases(&self) -> Vec<(String, String)> {
        self.lock().bases()
    }

    pub fn class_of_base(&self, base: &str) -> Option<String> {
        self.lock().class_of_base(base)
    }

    /// Stats da classe (com ao menos `min_n` ocorrências) e o peso aprendido de cada um.
    pub fn class_stats(&self, class: &str, min_n: usize) -> Vec<ClassStat> {
        self.lock().class_stats(class, min_n)
    }

    /// Destino para `TradeClient::set_listing_sink`.
    pub fn sink(&self) -> StoreSink {
        StoreSink { store: self.clone() }
    }
}

/// Converte o item em consulta: classe e base do `trade::plan`, mods casados via `StatDb`.
pub fn query_for(item: &Item, names: Option<&NameMap>, stats: &StatDb) -> Option<Query> {
    if !matches!(item.rarity, Rarity::Magic | Rarity::Rare) {
        return None;
    }
    let plan = trade::plan(item, names, stats, &TradeOpts::default(), 0).ok()?;
    let class = plan.category?;
    let mut out: Vec<(String, f64)> = Vec::new();
    for m in &item.mods {
        if matches!(m.kind, ModKind::Implicit | ModKind::Rune | ModKind::Enchant) {
            continue;
        }
        if let Some(sm) = stats.find(m.text, m.kind) {
            if !out.iter().any(|(id, _)| *id == sm.id) {
                out.push((sm.id, if sm.negated { -sm.value.abs() } else { sm.value }));
            }
        }
    }
    Some(Query { class, base: plan.type_en, ilvl: item.item_level, corrupted: item.flags.corrupted, instant: Some(true), stats: out })
}

/// Implementação de `ListingSink`: guarda cada anúncio baixado pelo `TradeClient`.
pub struct StoreSink {
    store: PriceStore,
}

impl StoreSink {
    /// Anúncios de outra liga são ignorados.
    pub fn record_listing(&self, league: &str, item_class: Option<&str>, raw: &Value) {
        {
            let g = self.store.lock();
            if !g.league.is_empty() && !g.league.eq_ignore_ascii_case(league) {
                return;
            }
        }
        self.store.ingest_listing(item_class, raw);
    }
}

impl ListingSink for StoreSink {
    fn record(&self, league: &str, item_class: Option<&str>, raw_listing_json: &Value) {
        self.record_listing(league, item_class, raw_listing_json);
    }
}

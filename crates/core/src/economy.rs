//! Cache local de preços (poe.ninja `/poe2/api/economy/...`) e consultas ao trade2.
//! Regra: nunca consultar o poe.ninja por item; atualizar o cache em lote, com intervalo.
//!
//! Unidade: todos os valores do poe.ninja PoE2 vêm em Divine Orb (`core.primary == "divine"`).
//! As taxas divine->exalted/chaos vêm em `core.rates` e ficam em `PriceCache`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BASE: &str = "https://poe.ninja/poe2/api/economy";
const USER_AGENT: &str = "ExileCodex/0.1";
const REQUEST_DELAY: Duration = Duration::from_millis(300);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Tipos do endpoint `exchange/current/overview` (moedas e afins).
pub const EXCHANGE_TYPES: &[&str] = &[
    "Currency", "Fragments", "Abyss", "UncutGems", "LineageSupportGems", "Essences", "SoulCores",
    "Idols", "Runes", "Ritual", "Expedition", "Delirium", "Breach", "Verisium", "Forgemarks",
];
/// Tipos do endpoint `stash/current/item/overview` (itens únicos e tablets).
pub const STASH_TYPES: &[&str] = &[
    "UniqueWeapons", "UniqueArmours", "UniqueAccessories", "UniqueFlasks", "UniqueCharms",
    "UniqueJewels", "UniqueSanctumRelics", "UniqueTablets", "PrecursorTablets",
];

/// Um preço. `value` está em Divine Orb.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Price {
    /// Nome de exibição (ex.: "Divine Orb").
    pub name: String,
    /// Valor em Divine Orb.
    pub value: f64,
    /// Tipo do poe.ninja de onde veio (ex.: "Currency", "UniqueWeapons").
    pub category: String,
    /// Volume negociado em Divine (só exchange).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    /// Anúncios que sustentam o preço (só stash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listings: Option<u32>,
    /// Base do item (só stash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Variante (ex.: "Magic"/"Rare" em tablets; só stash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrupted: Option<bool>,
}

impl Price {
    fn rank(&self) -> f64 {
        self.listings.map(f64::from).or(self.volume).unwrap_or(0.0)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Disk {
    league: String,
    fetched_at: u64,
    exalted_per_divine: f64,
    chaos_per_divine: f64,
    entries: Vec<Price>,
}

#[derive(Debug, Clone, Default)]
pub struct PriceCache {
    pub league: String,
    /// Unix secs.
    pub fetched_at: u64,
    pub exalted_per_divine: f64,
    pub chaos_per_divine: f64,
    entries: Vec<Price>,
    index: HashMap<Box<str>, u32>,
}

#[derive(Debug, Clone, Default)]
pub struct SyncReport {
    pub league: String,
    pub entries: usize,
    /// (tipo, nº de linhas)
    pub ok: Vec<(String, usize)>,
    /// (tipo, erro)
    pub failed: Vec<(String, String)>,
    pub elapsed_ms: u128,
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `%LOCALAPPDATA%\ExileCodex\cache\prices.json` (fallback: `./cache/prices.json`).
pub fn default_cache_path() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(p) => PathBuf::from(p).join("ExileCodex").join("cache").join("prices.json"),
        None => PathBuf::from("cache").join("prices.json"),
    }
}

/// Normaliza para a chave do índice (minúsculas, sem espaços nas pontas).
fn norm(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Executa `f` com a chave normalizada, sem alocar no caso ASCII curto.
fn with_key<R>(name: &str, f: impl FnOnce(&str) -> R) -> R {
    let name = name.trim();
    if name.is_ascii() && name.len() <= 128 {
        let mut buf = [0u8; 128];
        let b = &mut buf[..name.len()];
        b.copy_from_slice(name.as_bytes());
        b.make_ascii_lowercase();
        // ASCII garantido, logo UTF-8 válido.
        f(std::str::from_utf8(b).unwrap_or(""))
    } else {
        f(&name.to_lowercase())
    }
}

impl PriceCache {
    fn from_disk(d: Disk) -> Self {
        let mut c = PriceCache {
            league: d.league,
            fetched_at: d.fetched_at,
            exalted_per_divine: d.exalted_per_divine,
            chaos_per_divine: d.chaos_per_divine,
            entries: Vec::with_capacity(d.entries.len()),
            index: HashMap::with_capacity(d.entries.len() * 2),
        };
        for p in d.entries {
            c.insert(p);
        }
        c
    }

    fn insert(&mut self, p: Price) {
        let key = norm(&p.name);
        let alt = p.variant.as_deref().or(p.base.as_deref()).map(|v| format!("{key}|{}", norm(v)));
        let idx = self.entries.len() as u32;
        let better = match self.index.get(key.as_str()) {
            Some(&old) => p.rank() > self.entries[old as usize].rank(),
            None => true,
        };
        if better {
            self.index.insert(key.into_boxed_str(), idx);
        }
        if let Some(a) = alt {
            self.index.insert(a.into_boxed_str(), idx);
        }
        self.entries.push(p);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Price> {
        self.entries.iter()
    }

    /// Busca O(1) por nome (sem distinção de maiúsculas). Em nomes repetidos
    /// (mesmo único com bases/variantes diferentes) devolve o de mais anúncios.
    pub fn lookup(&self, name: &str) -> Option<&Price> {
        with_key(name, |k| self.index.get(k)).map(|&i| &self.entries[i as usize])
    }

    /// Busca por nome + variante ou base (ex.: `("Delirium Tablet", "Rare")`).
    pub fn lookup_variant(&self, name: &str, variant_or_base: &str) -> Option<&Price> {
        let mut k = name.trim().to_lowercase();
        k.push('|');
        k.push_str(&norm(variant_or_base));
        self.index.get(k.as_str()).map(|&i| &self.entries[i as usize])
    }

    pub fn to_exalted(&self, divine: f64) -> f64 {
        divine * self.exalted_per_divine
    }

    pub fn to_chaos(&self, divine: f64) -> f64 {
        divine * self.chaos_per_divine
    }

    pub fn is_stale(&self, max_age_secs: u64) -> bool {
        self.entries.is_empty() || now_secs().saturating_sub(self.fetched_at) > max_age_secs
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Escrita direta do JSON sem clonar as entradas.
        #[derive(Serialize)]
        struct DiskRef<'a> {
            league: &'a str,
            fetched_at: u64,
            exalted_per_divine: f64,
            chaos_per_divine: f64,
            entries: &'a [Price],
        }
        let d = DiskRef {
            league: &self.league,
            fetched_at: self.fetched_at,
            exalted_per_divine: self.exalted_per_divine,
            chaos_per_divine: self.chaos_per_divine,
            entries: &self.entries,
        };
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&d)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<PriceCache> {
        let bytes = std::fs::read(path).with_context(|| format!("lendo {}", path.display()))?;
        let d: Disk = serde_json::from_slice(&bytes)?;
        Ok(Self::from_disk(d))
    }

    /// Baixa tudo do poe.ninja, em sequência e com intervalo entre requisições.
    /// Falhas por tipo são reportadas e o resto é mantido.
    pub fn sync(league: Option<&str>) -> Result<(PriceCache, SyncReport)> {
        let t0 = std::time::Instant::now();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .user_agent(USER_AGENT)
            .build()
            .into();
        let league = match league {
            Some(l) => l.to_string(),
            None => {
                let ls: Vec<League> = agent
                    .get(&format!("{BASE}/leagues"))
                    .call()
                    .context("listando ligas")?
                    .body_mut()
                    .read_json()?;
                match ls.into_iter().next() {
                    Some(l) => l.id,
                    None => bail!("poe.ninja não devolveu ligas"),
                }
            }
        };
        let mut cache = PriceCache { league: league.clone(), ..Default::default() };
        let mut report = SyncReport { league: league.clone(), ..Default::default() };
        let jobs = EXCHANGE_TYPES
            .iter()
            .map(|t| (true, *t))
            .chain(STASH_TYPES.iter().map(|t| (false, *t)));
        for (exchange, ty) in jobs {
            std::thread::sleep(REQUEST_DELAY);
            let path = if exchange {
                "exchange/current/overview"
            } else {
                "stash/current/item/overview"
            };
            let res = agent
                .get(&format!("{BASE}/{path}"))
                .query("league", &league)
                .query("type", ty)
                .call()
                .map_err(anyhow::Error::from)
                .and_then(|mut r| Ok(r.body_mut().read_to_vec()?));
            let outcome = res.and_then(|body| {
                if exchange {
                    cache.ingest_exchange(ty, &body)
                } else {
                    cache.ingest_stash(ty, &body)
                }
            });
            match outcome {
                Ok(n) => report.ok.push((ty.to_string(), n)),
                Err(e) => report.failed.push((ty.to_string(), format!("{e:#}"))),
            }
        }
        if cache.is_empty() {
            bail!("nenhum preço obtido: {:?}", report.failed);
        }
        cache.fetched_at = now_secs();
        report.entries = cache.len();
        report.elapsed_ms = t0.elapsed().as_millis();
        Ok((cache, report))
    }

    /// Interpreta uma resposta `exchange`. Devolve o nº de linhas aproveitadas.
    pub fn ingest_exchange(&mut self, ty: &str, body: &[u8]) -> Result<usize> {
        let r: ExchangeResp = serde_json::from_slice(body)?;
        self.take_rates(&r.core);
        let names: HashMap<&str, &str> =
            r.items.iter().map(|i| (i.id.as_str(), i.name.as_str())).collect();
        let mut n = 0;
        for l in &r.lines {
            let Some(name) = names.get(l.id.as_str()) else { continue };
            self.insert(Price {
                name: (*name).to_string(),
                value: l.primary_value,
                category: ty.to_string(),
                volume: l.volume_primary_value,
                listings: None,
                base: None,
                variant: None,
                corrupted: None,
            });
            n += 1;
        }
        Ok(n)
    }

    /// Interpreta uma resposta `stash/item`. Devolve o nº de linhas.
    pub fn ingest_stash(&mut self, ty: &str, body: &[u8]) -> Result<usize> {
        let r: StashResp = serde_json::from_slice(body)?;
        self.take_rates(&r.core);
        let n = r.lines.len();
        for l in r.lines {
            self.insert(Price {
                name: l.name,
                value: l.primary_value,
                category: ty.to_string(),
                volume: None,
                listings: l.listing_count,
                base: l.base_type,
                variant: l.variant,
                corrupted: l.corrupted,
            });
        }
        Ok(n)
    }

    fn take_rates(&mut self, core: &Core) {
        if self.exalted_per_divine == 0.0 {
            self.exalted_per_divine = core.rates.get("exalted").copied().unwrap_or(0.0);
        }
        if self.chaos_per_divine == 0.0 {
            self.chaos_per_divine = core.rates.get("chaos").copied().unwrap_or(0.0);
        }
    }
}

#[derive(Deserialize)]
struct League {
    id: String,
}

#[derive(Deserialize, Default)]
struct Core {
    #[serde(default)]
    rates: HashMap<String, f64>,
}

#[derive(Deserialize)]
struct ExchangeResp {
    #[serde(default)]
    core: Core,
    #[serde(default)]
    lines: Vec<ExLine>,
    #[serde(default)]
    items: Vec<ExItem>,
}

#[derive(Deserialize)]
struct ExLine {
    id: String,
    #[serde(rename = "primaryValue")]
    primary_value: f64,
    #[serde(rename = "volumePrimaryValue")]
    volume_primary_value: Option<f64>,
}

#[derive(Deserialize)]
struct ExItem {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct StashResp {
    #[serde(default)]
    core: Core,
    #[serde(default)]
    lines: Vec<StLine>,
}

#[derive(Deserialize)]
struct StLine {
    name: String,
    #[serde(rename = "baseType")]
    base_type: Option<String>,
    variant: Option<String>,
    #[serde(rename = "primaryValue")]
    primary_value: f64,
    #[serde(rename = "listingCount")]
    listing_count: Option<u32>,
    corrupted: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const EX: &[u8] = include_bytes!("../tests/fixtures/ninja/exchange_currency.json");
    const ST: &[u8] = include_bytes!("../tests/fixtures/ninja/stash_uniques.json");

    fn cache() -> PriceCache {
        let mut c = PriceCache { league: "Test".into(), fetched_at: now_secs(), ..Default::default() };
        assert_eq!(c.ingest_exchange("Currency", EX).unwrap(), 3);
        assert_eq!(c.ingest_stash("UniqueWeapons", ST).unwrap(), 4);
        c
    }

    #[test]
    fn exchange_shape() {
        let c = cache();
        let p = c.lookup("orb of alchemy").unwrap();
        assert_eq!(p.category, "Currency");
        assert!((p.value - 0.003727).abs() < 1e-9);
        assert_eq!(c.lookup("DIVINE ORB").unwrap().value, 1.0);
        assert!((c.to_exalted(1.0) - 301.1).abs() < 1e-9);
        assert!((c.to_chaos(1.0) - 26.52).abs() < 1e-9);
    }

    #[test]
    fn stash_shape_and_variants() {
        let c = cache();
        let p = c.lookup("Runeseeker's Call").unwrap();
        assert_eq!(p.listings, Some(17));
        assert_eq!(p.base.as_deref(), Some("Runemastered Runic Fork"));
        // nome repetido: o primário é o de mais anúncios; variantes ficam acessíveis
        assert_eq!(c.lookup("delirium tablet").unwrap().variant.as_deref(), Some("Normal"));
        assert_eq!(c.lookup_variant("Delirium Tablet", "Rare").unwrap().value, 0.4);
        assert_eq!(
            c.lookup_variant("Blood of the Warrior", "gargantuan life flask").unwrap().listings,
            Some(40)
        );
    }

    #[test]
    fn misses() {
        let c = cache();
        assert!(c.lookup("nope").is_none());
        assert!(c.lookup("ghost-line").is_none());
        assert!(c.lookup_variant("Delirium Tablet", "Magic").is_none());
        assert!(c.lookup("ação ÉPICA").is_none()); // caminho não-ASCII
    }

    #[test]
    fn staleness() {
        let mut c = cache();
        assert!(!c.is_stale(60));
        c.fetched_at = now_secs() - 7200;
        assert!(c.is_stale(3600));
        assert!(!c.is_stale(86400));
        assert!(PriceCache::default().is_stale(u64::MAX));
    }

    #[test]
    fn save_load_roundtrip() {
        let c = cache();
        let dir = std::env::temp_dir().join(format!("exc-econ-{}", std::process::id()));
        let path = dir.join("sub").join("prices.json");
        c.save(&path).unwrap();
        let l = PriceCache::load(&path).unwrap();
        assert_eq!(l.len(), c.len());
        assert_eq!(l.league, "Test");
        assert_eq!(l.lookup("divine orb"), c.lookup("divine orb"));
        assert_eq!(l.lookup_variant("delirium tablet", "rare"), c.lookup_variant("delirium tablet", "rare"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn default_path_shape() {
        assert!(default_cache_path().ends_with("prices.json"));
    }
}

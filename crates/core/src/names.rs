//! Tradução de nomes de itens do idioma do cliente (pt-BR) para o inglês,
//! usado pelo poe.ninja e pelo Path of Building.
//!
//! Fontes (ver docs/HISTORICO.md):
//! - Principal: `pt/items.ndjson` do Exiled Exchange 2 (MIT), com pares explícitos
//!   `name` (pt) -> `refName` (en) de moedas, bases, únicos, gemas e gemas brutas por nível.
//! - Complemento: `trade2/data/static` oficial em pt e em en, pareado pelo `id`
//!   (só acrescenta o que a fonte principal não tem; nunca sobrescreve).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

const USER_AGENT: &str = "ExileCodex/0.1";
const TIMEOUT: Duration = Duration::from_secs(30);
const EE2_URL: &str =
    "https://raw.githubusercontent.com/Kvan7/Exiled-Exchange-2/master/renderer/public/data";

/// `%LOCALAPPDATA%\ExileCodex\cache\names_<lang>.json` (fallback: `./cache/...`).
pub fn default_names_path(lang: &str) -> PathBuf {
    let file = format!("names_{lang}.json");
    match std::env::var_os("LOCALAPPDATA") {
        Some(p) => PathBuf::from(p).join("ExileCodex").join("cache").join(file),
        None => PathBuf::from("cache").join(file),
    }
}

/// Executa `f` com a chave normalizada (minúsculas, sem espaços nas pontas),
/// sem alocar no caso ASCII curto. Mesmo truque do economy.rs.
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

#[derive(Serialize, Deserialize)]
struct Disk {
    lang: String,
    fetched_at: u64,
    collisions: u32,
    /// (chave pt normalizada, nome em inglês), ordenado pela chave.
    pairs: Vec<(String, String)>,
}

/// Mapa nome pt -> nome en. Consulta O(1) sem distinção de maiúsculas.
pub struct NameMap {
    pub lang: String,
    pub fetched_at: u64,
    /// Chaves pt com mais de um nome inglês distinto (resolvidas por prioridade).
    pub collisions: u32,
    map: HashMap<String, String>,
}

#[derive(Deserialize)]
struct Ee2Line {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "refName")]
    ref_name: String,
    #[serde(default)]
    namespace: String,
}

#[derive(Deserialize)]
struct StaticResp {
    result: Vec<StaticCat>,
}
#[derive(Deserialize)]
struct StaticCat {
    id: String,
    entries: Vec<StaticEntry>,
}
#[derive(Deserialize)]
struct StaticEntry {
    id: Option<String>,
    text: Option<String>,
}

fn prio(namespace: &str) -> u8 {
    match namespace {
        "UNIQUE" => 0,
        "ITEM" => 1,
        "GEM" => 2,
        _ => 3,
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl NameMap {
    /// Traduz um nome pt para o inglês. `None` = desconhecido (use o texto original).
    pub fn to_en(&self, pt: &str) -> Option<&str> {
        with_key(pt, |k| self.map.get(k)).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Monta o mapa a partir dos textos já baixados (testável sem rede).
    /// `static_pt`/`static_en` são as respostas de `trade2/data/static` (opcionais).
    pub fn from_sources(
        lang: &str,
        ee2_ndjson: &str,
        static_pt: Option<&str>,
        static_en: Option<&str>,
    ) -> Result<NameMap> {
        // (chave, en, prioridade)
        let mut cands: Vec<(String, u8, String)> = Vec::with_capacity(5000);
        for line in ee2_ndjson.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let l: Ee2Line = serde_json::from_str(line).context("linha inválida no ndjson")?;
            if l.name.is_empty() || l.ref_name.is_empty() {
                continue;
            }
            cands.push((l.name.trim().to_lowercase(), prio(&l.namespace), l.ref_name));
        }
        if cands.is_empty() {
            bail!("fonte principal vazia");
        }
        if let (Some(p), Some(e)) = (static_pt, static_en) {
            let p: StaticResp = serde_json::from_str(p).context("static pt")?;
            let e: StaticResp = serde_json::from_str(e).context("static en")?;
            let en_by_id: HashMap<(&str, &str), &str> = e
                .result
                .iter()
                .flat_map(|c| {
                    c.entries.iter().filter_map(move |x| {
                        Some(((c.id.as_str(), x.id.as_deref()?), x.text.as_deref()?))
                    })
                })
                .collect();
            for c in &p.result {
                for x in &c.entries {
                    let (Some(id), Some(t)) = (x.id.as_deref(), x.text.as_deref()) else {
                        continue;
                    };
                    if let Some(en) = en_by_id.get(&(c.id.as_str(), id)) {
                        cands.push((t.trim().to_lowercase(), 3, (*en).to_string()));
                    }
                }
            }
        }
        // Determinístico: por chave, depois prioridade, depois nome en.
        cands.sort();
        let mut pairs: Vec<(String, String)> = Vec::with_capacity(cands.len());
        let mut collisions = 0u32;
        let mut last_collided = false;
        for (k, _, en) in cands {
            match pairs.last() {
                Some((lk, len)) if *lk == k => {
                    if *len != en && !last_collided {
                        collisions += 1;
                        last_collided = true;
                    }
                }
                _ => {
                    last_collided = false;
                    pairs.push((k, en));
                }
            }
        }
        Ok(Self::from_pairs(lang, now_secs(), collisions, pairs))
    }

    fn from_pairs(lang: &str, fetched_at: u64, collisions: u32, pairs: Vec<(String, String)>) -> Self {
        let mut map = HashMap::with_capacity(pairs.len());
        map.extend(pairs);
        NameMap { lang: lang.to_string(), fetched_at, collisions, map }
    }

    /// Baixa as fontes (3 requisições, em sequência) e monta o mapa.
    /// Falha do complemento (`static`) não derruba a construção.
    pub fn build(lang: &str) -> Result<NameMap> {
        if !lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || lang.is_empty() {
            bail!("idioma inválido: {lang}");
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .user_agent(USER_AGENT)
            .build()
            .into();
        let get = |url: &str| -> Result<String> {
            Ok(agent
                .get(url)
                .call()
                .with_context(|| format!("GET {url}"))?
                .body_mut()
                .with_config()
                .limit(32 * 1024 * 1024)
                .read_to_string()?)
        };
        let main = get(&format!("{EE2_URL}/{lang}/items.ndjson"))?;
        // Site do jogo no idioma: br para pt; sem site conhecido, só a fonte principal.
        let site = match lang {
            "pt" => Some("br"),
            _ => None,
        };
        let (sp, se) = match site {
            Some(s) => {
                std::thread::sleep(Duration::from_millis(1500));
                let p = get(&format!("https://{s}.pathofexile.com/api/trade2/data/static")).ok();
                std::thread::sleep(Duration::from_millis(1500));
                let e = get("https://www.pathofexile.com/api/trade2/data/static").ok();
                (p, e)
            }
            None => (None, None),
        };
        Self::from_sources(lang, &main, sp.as_deref(), se.as_deref())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Ordenado para saída determinística.
        let sorted: BTreeMap<&str, &str> =
            self.map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        #[derive(Serialize)]
        struct DiskRef<'a> {
            lang: &'a str,
            fetched_at: u64,
            collisions: u32,
            pairs: Vec<(&'a str, &'a str)>,
        }
        let d = DiskRef {
            lang: &self.lang,
            fetched_at: self.fetched_at,
            collisions: self.collisions,
            pairs: sorted.into_iter().collect(),
        };
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&d)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<NameMap> {
        let bytes = std::fs::read(path).with_context(|| format!("lendo {}", path.display()))?;
        let d: Disk = serde_json::from_slice(&bytes)?;
        Ok(Self::from_pairs(&d.lang, d.fetched_at, d.collisions, d.pairs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NDJSON: &str = include_str!("../tests/fixtures/names/ee2_pt_items.ndjson");
    const STATIC_PT: &str = include_str!("../tests/fixtures/names/static_br.json");
    const STATIC_EN: &str = include_str!("../tests/fixtures/names/static_www.json");

    fn map() -> NameMap {
        NameMap::from_sources("pt", NDJSON, Some(STATIC_PT), Some(STATIC_EN)).unwrap()
    }

    #[test]
    fn lookups() {
        let m = map();
        assert_eq!(m.to_en("Orbe Exaltado"), Some("Exalted Orb"));
        assert_eq!(m.to_en("  orbe divino "), Some("Divine Orb"));
        assert_eq!(m.to_en("Coroa de Espinhos"), Some("Crown of Thorns"));
        assert_eq!(m.to_en("Coroa de Galhos"), Some("Twig Circlet"));
        assert_eq!(m.to_en("Faca de Esfolar"), Some("Skinning Knife"));
        assert_eq!(m.to_en("Gema de Habilidade Bruta (Nível 1)"), Some("Uncut Skill Gem (Level 1)"));
        assert_eq!(m.to_en("inexistente"), None);
    }

    #[test]
    fn static_supplements_without_overriding() {
        let m = map();
        // Pergaminho de Sabedoria só precisa existir (EE2 ou static).
        assert_eq!(m.to_en("Pergaminho de Sabedoria"), Some("Scroll of Wisdom"));
    }

    #[test]
    fn collisions_deterministic() {
        let nd = "{\"name\":\"X\",\"refName\":\"B\",\"namespace\":\"ITEM\"}\n\
                  {\"name\":\"x\",\"refName\":\"A\",\"namespace\":\"GEM\"}\n\
                  {\"name\":\"X\",\"refName\":\"C\",\"namespace\":\"UNIQUE\"}\n\
                  {\"name\":\"Y\",\"refName\":\"Z\",\"namespace\":\"ITEM\"}\n\
                  {\"name\":\"Y\",\"refName\":\"Z\",\"namespace\":\"UNIQUE\"}\n";
        let m = NameMap::from_sources("pt", nd, None, None).unwrap();
        assert_eq!(m.to_en("x"), Some("C")); // UNIQUE vence
        assert_eq!(m.to_en("y"), Some("Z"));
        assert_eq!(m.collisions, 1); // só X; Y tem o mesmo en
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn save_load_roundtrip() {
        let m = map();
        let dir = std::env::temp_dir().join(format!("exc-names-{}", std::process::id()));
        let path = dir.join("sub").join("names_pt.json");
        m.save(&path).unwrap();
        let l = NameMap::load(&path).unwrap();
        assert_eq!(l.len(), m.len());
        assert_eq!(l.collisions, m.collisions);
        assert_eq!(l.to_en("Orbe Exaltado"), Some("Exalted Orb"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_path_shape() {
        assert!(default_names_path("pt").ends_with("names_pt.json"));
    }

    #[test]
    #[ignore = "usa a rede"]
    fn network_build() {
        let m = NameMap::build("pt").unwrap();
        assert_eq!(m.to_en("Orbe Exaltado"), Some("Exalted Orb"));
        assert!(m.len() > 3000);
    }
}

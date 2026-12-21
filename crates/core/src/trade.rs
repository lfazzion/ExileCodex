//! Cliente do trade2 (pathofexile.com/api/trade2): precifica raros, mágicos e bases.
//!
//! Verificado ao vivo (dez/2026):
//! - Busca e fetch funcionam **sem POESESSID**. Os limites vêm em `X-Rate-Limit-*`
//!   (busca `5:10:60,15:60:300,30:300:1800,...`; fetch `12:4:10,16:12:300,...`) e são respeitados.
//! - O id de busca é determinístico: `base64url(gzip(query))`. A URL do site pode ser gerada
//!   sem rede (`search_url`); o id curto vindo do servidor é preferido quando existe.
//! - `data/stats` é público e idêntico em en/pt (`br.pathofexile.com`): o sufixo `stat_N`
//!   é o mesmo, então o texto pt basta para achar o id; não precisa parear com en.
//! - Um filtro de stat com dois valores ("Adiciona # a #") compara a **média** dos dois.

use crate::item::{Item, Lang, ModKind, Rarity};
use crate::names::NameMap;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const USER_AGENT: &str = "ExileCodex/0.1 (contact: none)";
const API: &str = "https://www.pathofexile.com/api/trade2";
const STATS_MAX_AGE_SECS: u64 = 7 * 24 * 3600;
/// Intervalo mínimo entre requisições do mesmo tipo no mesmo processo (o limite real vem do estado `X-Rate-Limit-*`).
const MIN_GAP: Duration = Duration::from_millis(250);
/// Validade de um resultado de trade em cache.
const RESULT_TTL_SECS: u64 = 30 * 60;
/// Máximo de resultados guardados (LRU).
const RESULT_MAX: usize = 500;
/// Espera máxima aceitável por janela de limite; acima disso, desiste com erro.
const MAX_WAIT_SECS: u64 = 90;

// ---------------------------------------------------------------------------------------
// Normalização de texto de mod e banco de stats
// ---------------------------------------------------------------------------------------

/// Prefixos de id de stat que o matcher indexa.
const KINDS: [&str; 7] =
    ["explicit", "implicit", "fractured", "crafted", "enchant", "rune", "desecrated"];

fn kind_bit(prefix: &str) -> Option<u8> {
    KINDS.iter().position(|k| *k == prefix).map(|i| 1u8 << i)
}

fn kind_of(k: ModKind) -> (&'static str, u8) {
    let (name, i) = match k {
        ModKind::Explicit | ModKind::Unique => ("explicit", 0),
        ModKind::Implicit => ("implicit", 1),
        ModKind::Fractured => ("fractured", 2),
        ModKind::Crafted => ("crafted", 3),
        ModKind::Enchant => ("enchant", 4),
        ModKind::Rune => ("rune", 5),
        ModKind::Desecrated => ("desecrated", 6),
    };
    (name, 1 << i)
}

/// Resultado da normalização de uma linha de mod.
#[derive(Debug, Clone, PartialEq)]
pub struct Norm {
    /// Chave: minúsculas, números viram `#`, sinais e faixas `(min-max)` removidos.
    pub key: String,
    /// Números lidos (com sinal), na ordem em que aparecem.
    pub nums: Vec<f64>,
}

/// Normaliza texto de mod. `template=true`: texto de `data/stats` (o `#` já é o marcador e
/// dígitos literais ficam como estão); `false`: linha do Ctrl+C (todo número vira `#`).
/// `dec_comma`: vírgula é separador decimal (pt-BR).
pub fn normalize(text: &str, template: bool, dec_comma: bool) -> Norm {
    let b = text.as_bytes();
    let mut key = String::with_capacity(text.len());
    let mut nums = Vec::new();
    let mut i = 0;
    let mut last_space = true;
    while i < b.len() {
        let c = b[i];
        if !template && c.is_ascii_digit() {
            // número: dígitos [. ou , dígitos]
            let mut raw = String::new();
            while i < b.len() && b[i].is_ascii_digit() {
                raw.push(b[i] as char);
                i += 1;
            }
            if i + 1 < b.len() && (b[i] == b'.' || (b[i] == b',' && dec_comma)) && b[i + 1].is_ascii_digit() {
                raw.push('.');
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    raw.push(b[i] as char);
                    i += 1;
                }
            } else {
                // milhar em inglês: 1,000
                while !dec_comma
                    && i + 3 < b.len() + 0
                    && b[i] == b','
                    && b[i + 1..i + 4].iter().all(u8::is_ascii_digit)
                    && b.get(i + 4).is_none_or(|x| !x.is_ascii_digit())
                {
                    raw.push_str(&text[i + 1..i + 4]);
                    i += 4;
                }
            }
            let mut v: f64 = raw.parse().unwrap_or(0.0);
            // faixa "(min-max)" logo após o número
            if i < b.len() && b[i] == b'(' {
                if let Some(rel) = text[i..].find(')') {
                    let inner = &text[i + 1..i + rel];
                    if inner.bytes().any(|x| x.is_ascii_digit())
                        && inner
                            .bytes()
                            .all(|x| x.is_ascii_digit() || matches!(x, b'+' | b'-' | b'.' | b',' | b'%' | b' '))
                    {
                        i += rel + 1;
                    }
                }
            }
            push_sign(&mut key, &mut v);
            nums.push(v);
            key.push('#');
            last_space = false;
            continue;
        }
        if template && c == b'#' {
            let mut v = 0.0;
            push_sign(&mut key, &mut v);
            key.push('#');
            last_space = false;
            i += 1;
            continue;
        }
        // caractere comum (UTF-8 completo)
        let ch = text[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
        if ch.is_whitespace() {
            if !last_space {
                key.push(' ');
                last_space = true;
            }
        } else {
            for l in ch.to_lowercase() {
                key.push(l);
            }
            last_space = false;
        }
    }
    while key.ends_with(' ') {
        key.pop();
    }
    Norm { key, nums }
}

/// Remove o sinal colado ao número que vai ser escrito e o aplica a `v`.
fn push_sign(key: &mut String, v: &mut f64) {
    if let Some(last) = key.chars().last() {
        if last == '+' || last == '-' {
            let before = key[..key.len() - 1].chars().last();
            if before.is_none() || before == Some(' ') {
                key.pop();
                if last == '-' {
                    *v = -*v;
                }
            }
        }
    }
}

/// Pares de palavras opostas: o trade só tem um lado ("increased"); o outro vira valor negativo.
const SWAPS: &[(&str, &str)] = &[
    ("reduced", "increased"),
    ("less", "more"),
    ("slower", "faster"),
    ("reduzido", "aumentado"),
    ("reduzida", "aumentada"),
    ("reduzidos", "aumentados"),
    ("reduzidas", "aumentadas"),
    ("menos", "mais"),
];

fn swapped_keys(key: &str) -> impl Iterator<Item = String> + '_ {
    SWAPS.iter().flat_map(move |&(a, b)| {
        [(a, b), (b, a)].into_iter().filter_map(move |(from, to)| {
            if !key.split(' ').any(|w| w == from) {
                return None;
            }
            Some(key.split(' ').map(|w| if w == from { to } else { w }).collect::<Vec<_>>().join(" "))
        })
    })
}

/// Um mod do item casado com um stat do trade.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatMatch {
    /// Id completo, ex.: `explicit.stat_1509134228`.
    pub id: String,
    /// Valor usado como referência (média se houver dois números).
    pub value: f64,
    /// O texto usava o lado oposto ("reduced"): o valor no trade é negativo.
    pub negated: bool,
    /// Outros stats com o mesmo texto (tradução pt funde stats distintos em inglês): 0 = sem ambiguidade.
    pub alts: u8,
}

/// Índice texto-normalizado -> stats. Busca O(1).
pub struct StatDb {
    pub lang: String,
    pub fetched_at: u64,
    /// chave -> [(sufixo "stat_N", máscara de tipos disponíveis)]
    map: HashMap<Box<str>, Vec<(Box<str>, u8)>>,
    /// sufixo "stat_N" -> texto original do modelo (para traduzir id -> texto).
    texts: HashMap<Box<str>, Box<str>>,
}

#[derive(Deserialize)]
struct StatsResp {
    result: Vec<StatsGroup>,
}
#[derive(Deserialize)]
struct StatsGroup {
    entries: Vec<StatsEntry>,
}
#[derive(Deserialize)]
struct StatsEntry {
    id: String,
    text: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct StatsDisk {
    v: u32,
    lang: String,
    fetched_at: u64,
    /// (chave, sufixo, máscara)
    entries: Vec<(String, String, u8)>,
    /// (sufixo, texto original); ausente em caches antigos.
    #[serde(default)]
    texts: Vec<(String, String)>,
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn cache_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(p) => PathBuf::from(p).join("ExileCodex").join("cache"),
        None => PathBuf::from("cache"),
    }
}

/// `%LOCALAPPDATA%\ExileCodex\cache\trade_stats_<lang>.json`.
pub fn default_stats_path(lang: &str) -> PathBuf {
    cache_dir().join(format!("trade_stats_{lang}.json"))
}

impl StatDb {
    /// Monta o índice a partir da resposta de `data/stats` (testável sem rede).
    pub fn from_json(lang: &str, json: &str) -> Result<StatDb> {
        let r: StatsResp = serde_json::from_str(json).context("data/stats inválido")?;
        let dec_comma = lang == "pt";
        let mut map: HashMap<Box<str>, Vec<(Box<str>, u8)>> = HashMap::with_capacity(6000);
        let mut texts: HashMap<Box<str>, Box<str>> = HashMap::with_capacity(6000);
        for g in &r.result {
            for e in &g.entries {
                let Some(text) = e.text.as_deref() else { continue };
                let Some((prefix, suffix)) = e.id.split_once('.') else { continue };
                let Some(bit) = kind_bit(prefix) else { continue };
                if text.contains('\n') {
                    continue; // mods de várias linhas chegam separados no Ctrl+C
                }
                let key = normalize(text, true, dec_comma).key;
                texts.entry(suffix.into()).or_insert_with(|| text.into());
                let slots = map.entry(key.into_boxed_str()).or_default();
                match slots.iter_mut().find(|(s, _)| &**s == suffix) {
                    Some((_, m)) => *m |= bit,
                    None => slots.push((suffix.into(), bit)),
                }
            }
        }
        if map.is_empty() {
            bail!("data/stats sem entradas utilizáveis");
        }
        Ok(StatDb { lang: lang.to_string(), fetched_at: now_secs(), map, texts })
    }

    /// Texto original (com `#`) de um stat, pelo id completo (`explicit.stat_N`) ou sufixo (`stat_N`).
    pub fn template(&self, id: &str) -> Option<&str> {
        let suffix = id.split_once('.').map_or(id, |(_, s)| s);
        self.texts.get(suffix).map(|t| &**t)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Chaves com mais de um stat distinto para o mesmo tipo (ambíguas; vence o primeiro).
    pub fn ambiguous(&self) -> usize {
        self.map
            .values()
            .filter(|v| (0..KINDS.len()).any(|i| v.iter().filter(|(_, m)| m & (1 << i) != 0).count() > 1))
            .count()
    }

    fn pick(slots: &[(Box<str>, u8)], kind: ModKind) -> Option<(String, u8)> {
        let (name, bit) = kind_of(kind);
        let alts = slots.iter().filter(|(_, m)| m & bit != 0).count().saturating_sub(1).min(255) as u8;
        let hit = slots
            .iter()
            .find(|(_, m)| m & bit != 0)
            // Tipo ausente (ex.: desecrated sem stat próprio): cai para explicit.
            .map(|(s, _)| (name, s))
            .or_else(|| slots.iter().find(|(_, m)| m & 1 != 0).map(|(s, _)| ("explicit", s)))?;
        Some((format!("{}.{}", hit.0, hit.1), alts))
    }

    /// Casa uma linha de mod (do Ctrl+C, en ou pt) com um stat do trade.
    pub fn find(&self, text: &str, kind: ModKind) -> Option<StatMatch> {
        let n = normalize(text, false, self.lang == "pt");
        let value = |negated: bool| -> f64 {
            let v = match n.nums.as_slice() {
                [] => 0.0,
                [a] => *a,
                [a, b, ..] => (a + b) / 2.0,
            };
            if negated { v.abs() } else { v }
        };
        if let Some(slots) = self.map.get(n.key.as_str()) {
            if let Some((id, alts)) = Self::pick(slots, kind) {
                return Some(StatMatch { id, value: value(false), negated: false, alts });
            }
        }
        for alt in swapped_keys(&n.key) {
            if let Some(slots) = self.map.get(alt.as_str()) {
                if let Some((id, alts)) = Self::pick(slots, kind) {
                    return Some(StatMatch { id, value: value(true), negated: true, alts });
                }
            }
        }
        None
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut entries: Vec<(&str, &str, u8)> = Vec::with_capacity(self.map.len() * 2);
        for (k, v) in &self.map {
            for (s, m) in v {
                entries.push((k, s, *m));
            }
        }
        entries.sort();
        #[derive(Serialize)]
        struct Ref<'a> {
            v: u32,
            lang: &'a str,
            fetched_at: u64,
            entries: Vec<(&'a str, &'a str, u8)>,
            texts: Vec<(&'a str, &'a str)>,
        }
        let mut texts: Vec<(&str, &str)> = self.texts.iter().map(|(k, v)| (&**k, &**v)).collect();
        texts.sort();
        let d = Ref { v: 1, lang: &self.lang, fetched_at: self.fetched_at, entries, texts };
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&d)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<StatDb> {
        let bytes = std::fs::read(path).with_context(|| format!("lendo {}", path.display()))?;
        let d: StatsDisk = serde_json::from_slice(&bytes)?;
        if d.v != 1 {
            bail!("versão de cache desconhecida");
        }
        let mut map: HashMap<Box<str>, Vec<(Box<str>, u8)>> = HashMap::with_capacity(d.entries.len());
        for (k, s, m) in d.entries {
            map.entry(k.into_boxed_str()).or_default().push((s.into_boxed_str(), m));
        }
        let texts = d.texts.into_iter().map(|(s, t)| (s.into_boxed_str(), t.into_boxed_str())).collect();
        Ok(StatDb { lang: d.lang, fetched_at: d.fetched_at, map, texts })
    }

    /// Cache semanal em disco; baixa se ausente ou velho (e mantém o velho se a rede falhar).
    pub fn load_or_fetch(lang: &str) -> Result<StatDb> {
        let path = default_stats_path(lang);
        let cached = StatDb::load(&path).ok();
        // Cache do formato antigo (sem textos de modelo) conta como ausente: rebaixa sozinho.
        let fresh = cached.as_ref().is_some_and(|c| !c.texts.is_empty() && now_secs().saturating_sub(c.fetched_at) < STATS_MAX_AGE_SECS);
        if fresh {
            return cached.ok_or_else(|| anyhow::anyhow!("cache"));
        }
        match Self::fetch(lang) {
            Ok(db) => {
                let _ = db.save(&path);
                Ok(db)
            }
            Err(e) => match cached {
                Some(c) => Ok(c),
                None => Err(e),
            },
        }
    }

    /// Baixa `data/stats` (público; `br.` para pt, `www.` para en).
    pub fn fetch(lang: &str) -> Result<StatDb> {
        let host = match lang {
            "pt" => "br",
            "en" => "www",
            _ => bail!("idioma sem site conhecido: {lang}"),
        };
        let mut http = Http::new()?;
        let (st, body, _) = http.send("GET", &format!("https://{host}.pathofexile.com/api/trade2/data/stats"), None, "static")?;
        if st != 200 {
            bail!("data/stats: HTTP {st}");
        }
        StatDb::from_json(lang, &body)
    }
}

// ---------------------------------------------------------------------------------------
// Categoria a partir da classe do item (fallback quando a base não é conhecida)
// ---------------------------------------------------------------------------------------

/// Categoria do filtro do trade para a classe do item. Em pt só estão confirmadas
/// Adagas, Elmos, Frascos de Vida e Patuás; o resto é inferido.
pub fn category_for(item_class: &str) -> Option<&'static str> {
    let c = item_class.trim().to_lowercase();
    Some(match c.as_str() {
        "daggers" | "adagas" => "weapon.dagger",
        "claws" | "garras" => "weapon.claw",
        "one hand swords" | "espadas de uma mão" => "weapon.onesword",
        "one hand axes" | "machados de uma mão" => "weapon.oneaxe",
        "one hand maces" | "maças de uma mão" => "weapon.onemace",
        "spears" | "lanças" => "weapon.spear",
        "flails" | "mangais" => "weapon.flail",
        "two hand swords" | "espadas de duas mãos" => "weapon.twosword",
        "two hand axes" | "machados de duas mãos" => "weapon.twoaxe",
        "two hand maces" | "maças de duas mãos" => "weapon.twomace",
        "quarterstaves" | "bastões" => "weapon.warstaff",
        "bows" | "arcos" => "weapon.bow",
        "crossbows" | "bestas" => "weapon.crossbow",
        "wands" | "varinhas" => "weapon.wand",
        "sceptres" | "cetros" => "weapon.sceptre",
        "staves" | "cajados" => "weapon.staff",
        "talismans" | "talismãs" => "weapon.talisman",
        "helmets" | "elmos" => "armour.helmet",
        "body armours" | "armaduras de corpo" => "armour.chest",
        "gloves" | "luvas" => "armour.gloves",
        "boots" | "botas" => "armour.boots",
        "quivers" | "aljavas" => "armour.quiver",
        "shields" | "escudos" => "armour.shield",
        "foci" | "focos" => "armour.focus",
        "bucklers" | "broquéis" => "armour.buckler",
        "amulets" | "amuletos" => "accessory.amulet",
        "rings" | "anéis" => "accessory.ring",
        "belts" | "cintos" => "accessory.belt",
        "life flasks" | "frascos de vida" => "flask.life",
        "mana flasks" | "frascos de mana" => "flask.mana",
        "charms" | "patuás" => "flask.charm",
        "jewels" | "joias" => "jewel",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------
// Consulta
// ---------------------------------------------------------------------------------------

/// Taxas de câmbio em relação ao divine (do `PriceCache`), para normalizar preços.
#[derive(Debug, Clone, Default)]
pub struct Rates {
    pub exalted_per_divine: f64,
    pub chaos_per_divine: f64,
    /// Outras moedas do trade (`regal`, `alch`, `vaal`, ...) -> valor de 1 unidade em divine.
    pub others: HashMap<String, f64>,
}

impl Rates {
    pub fn to_divine(&self, amount: f64, currency: &str) -> Option<f64> {
        match currency {
            "divine" => Some(amount),
            "exalted" if self.exalted_per_divine > 0.0 => Some(amount / self.exalted_per_divine),
            "chaos" if self.chaos_per_divine > 0.0 => Some(amount / self.chaos_per_divine),
            other => self.others.get(other).map(|v| v * amount),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TradeOpts {
    pub rates: Option<Rates>,
    /// `securable` (compra instantânea, aba de mercador; vendedor pode estar offline), `available`
    /// (instantânea + em pessoa), `online` (em pessoa, por sussurro) ou `any`.
    pub status: String,
    /// Quantos anúncios baixar (máx. 10 por requisição).
    pub fetch_n: usize,
    /// Quantos dos mais baratos entram na mediana.
    pub median_n: usize,
    /// Fração do valor rolado usada como mínimo (0,9 = 90%).
    pub min_ratio: f64,
    /// Afrouxa a busca (sem base; depois mínimos menores) se houver poucos anúncios.
    pub relax: bool,
    /// Ignora o cache de resultados (exato e parecido) e consulta a rede; o resultado novo é gravado.
    pub fresh: bool,
}

impl Default for TradeOpts {
    fn default() -> Self {
        TradeOpts { rates: None, status: "securable".into(), fetch_n: 10, median_n: 5, min_ratio: 0.9, relax: true, fresh: false }
    }
}

/// Mod casado e o filtro gerado para ele.
#[derive(Debug, Clone, Serialize)]
pub struct MatchedMod {
    pub text: String,
    pub id: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// Plano de busca: a consulta e o que foi (ou não) casado. Sem rede.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub query: Value,
    pub matched: Vec<MatchedMod>,
    pub unmatched: Vec<String>,
    /// Implícitos, runas e encantamentos: não entram nos filtros.
    pub ignored: usize,
    pub type_en: Option<String>,
    pub category: Option<String>,
    pub warnings: Vec<String>,
}

fn round_up(x: f64, whole: bool) -> f64 {
    if whole { (x - 1e-9).ceil() } else { (x * 100.0 - 1e-6).ceil() / 100.0 }
}

/// Mínimo (ou máximo, se invertido) a partir do valor rolado.
fn bounds(m: &StatMatch, ratio: f64) -> (Option<f64>, Option<f64>) {
    let whole = (m.value - m.value.round()).abs() < 1e-9;
    if m.negated {
        // "reduzido em 20%": no trade vale -20; "pelo menos tão bom" = max de -ratio*20.
        (None, Some(-round_up(ratio * m.value.abs(), whole)))
    } else if m.value >= 0.0 {
        (Some(round_up(ratio * m.value, whole)), None)
    } else {
        (Some(((2.0 - ratio) * m.value * 100.0).floor() / 100.0), None)
    }
}

/// Base em inglês: traduz via `names` (pt); em mágicos remove os nomes dos afixos.
fn resolve_base(item: &Item, names: Option<&NameMap>) -> Option<String> {
    let mut base = item.base_type.to_string();
    if item.rarity == Rarity::Magic {
        // O nome do mágico é "prefixo base sufixo" (en) ou "base prefixo sufixo" (pt):
        // tirar os nomes dos afixos (só no formato avançado) deixa a base.
        let mut stripped = false;
        for m in &item.mods {
            if let Some(n) = m.name {
                if base.contains(n) {
                    base = base.replacen(n, " ", 1);
                    stripped = true;
                }
            }
        }
        if !stripped {
            return None;
        }
        base = base.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    if base.is_empty() {
        return None;
    }
    match item.lang {
        Lang::En => Some(base),
        Lang::PtBr => names.and_then(|n| n.to_en(&base)).map(str::to_string),
    }
}

/// Monta a consulta. `relax`: 0 = base + mods; 1 = sem base (só categoria; em bases normais: aceita
/// qualquer raridade não única); 2 = idem com mínimos menores.
pub fn plan(item: &Item, names: Option<&NameMap>, stats: &StatDb, opts: &TradeOpts, relax: u8) -> Result<Plan> {
    if !matches!(item.rarity, Rarity::Normal | Rarity::Magic | Rarity::Rare | Rarity::Unique) {
        bail!("raridade {:?} não tem busca de trade neste módulo (use `exc price`)", item.rarity);
    }
    let mut warnings = Vec::new();
    let category = category_for(item.item_class);
    let base_en = resolve_base(item, names);
    if base_en.is_none() {
        warnings.push(match item.lang {
            Lang::PtBr => "base não traduzida (rode `exc sync`); buscando só pela categoria".to_string(),
            Lang::En => "base do mágico indeterminada; buscando só pela categoria".to_string(),
        });
    }
    let ratio = if relax >= 2 { (opts.min_ratio - 0.15).max(0.5) } else { opts.min_ratio };

    let mut matched = Vec::new();
    let mut unmatched = Vec::new();
    let mut ignored = 0usize;
    if matches!(item.rarity, Rarity::Magic | Rarity::Rare) {
        for m in &item.mods {
            if matches!(m.kind, ModKind::Implicit | ModKind::Rune | ModKind::Enchant) {
                ignored += 1;
                continue;
            }
            match stats.find(m.text, m.kind) {
                Some(sm) => {
                    let (min, max) = bounds(&sm, ratio);
                    if sm.alts > 0 {
                        warnings.push(format!("mod ambíguo ({} alternativas): {}", sm.alts, m.text));
                    }
                    matched.push(MatchedMod { text: m.text.to_string(), id: sm.id, min, max });
                }
                None => unmatched.push(m.text.to_string()),
            }
        }
    }

    let use_type = relax == 0 || category.is_none() || item.rarity == Rarity::Normal;
    let mut q = serde_json::Map::new();
    q.insert("status".into(), json!({ "option": opts.status }));
    if let (true, Some(b)) = (use_type, base_en.as_deref()) {
        q.insert("type".into(), json!(b));
    }
    if item.rarity == Rarity::Unique {
        let nm = item.name.map(|n| names.and_then(|m| m.to_en(n)).unwrap_or(n));
        if let Some(n) = nm {
            q.insert("name".into(), json!(n));
        }
    }
    if !matched.is_empty() {
        let f: Vec<Value> = matched
            .iter()
            .map(|m| {
                let mut v = serde_json::Map::new();
                if let Some(x) = m.min {
                    v.insert("min".into(), json!(x));
                }
                if let Some(x) = m.max {
                    v.insert("max".into(), json!(x));
                }
                json!({ "id": m.id, "value": Value::Object(v), "disabled": false })
            })
            .collect();
        q.insert("stats".into(), json!([{ "type": "and", "filters": f }]));
    }
    let mut type_filters = serde_json::Map::new();
    if !(use_type && base_en.is_some()) {
        if let Some(c) = category {
            type_filters.insert("category".into(), json!({ "option": c }));
        }
    }
    match item.rarity {
        Rarity::Normal => {
            // Afrouxado: qualquer não-único serve de referência para o preço da base.
            let r = if relax >= 1 { "nonunique" } else { "normal" };
            type_filters.insert("rarity".into(), json!({ "option": r }));
            if let Some(l) = item.item_level {
                type_filters.insert("ilvl".into(), json!({ "min": l }));
            }
        }
        // Só a base importa quando nenhum mod foi casado.
        Rarity::Magic | Rarity::Rare if matched.is_empty() => {
            if let Some(l) = item.item_level {
                type_filters.insert("ilvl".into(), json!({ "min": l }));
            }
        }
        _ => {}
    }
    let mut filters = serde_json::Map::new();
    if !type_filters.is_empty() {
        filters.insert("type_filters".into(), json!({ "filters": Value::Object(type_filters) }));
    }
    if item.rarity != Rarity::Unique {
        let c = if item.flags.corrupted { "true" } else { "false" };
        filters.insert("misc_filters".into(), json!({ "filters": { "corrupted": { "option": c } } }));
    }
    if !filters.is_empty() {
        q.insert("filters".into(), Value::Object(filters));
    }
    if !q.contains_key("type") && !q.contains_key("stats") && category.is_none() {
        bail!("não foi possível determinar a base nem a categoria do item");
    }
    Ok(Plan {
        query: json!({ "query": Value::Object(q), "sort": { "price": "asc" } }),
        matched,
        unmatched,
        ignored,
        type_en: base_en,
        category: category.map(str::to_string),
        warnings,
    })
}

// ---------------------------------------------------------------------------------------
// URL de busca offline: id = base64url(gzip(query))
// ---------------------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// gzip válido sem compressão (blocos "stored"): evita dependência de um compressor.
fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    let mut chunks = data.chunks(65535).peekable();
    if data.is_empty() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(c) = chunks.next() {
        let last = chunks.peek().is_none();
        out.push(last as u8);
        out.extend_from_slice(&(c.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        out.extend_from_slice(c);
    }
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn base64url(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut s = String::with_capacity(data.len() * 4 / 3 + 4);
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        if ch.len() > 1 {
            s.push(T[(n >> 6) as usize & 63] as char);
        }
        if ch.len() > 2 {
            s.push(T[n as usize & 63] as char);
        }
    }
    s
}

/// Id de busca stateless (aceito pelo site e pela API de fetch).
pub fn query_id(plan_query: &Value) -> String {
    let inner = plan_query.get("query").unwrap_or(plan_query);
    base64url(&gzip_stored(inner.to_string().as_bytes()))
}

fn enc_league(league: &str) -> String {
    let mut s = String::new();
    for b in league.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// URL do site para abrir a busca.
pub fn search_url(league: &str, id: &str) -> String {
    format!("https://www.pathofexile.com/trade2/search/poe2/{}/{id}", enc_league(league))
}

// ---------------------------------------------------------------------------------------
// HTTP com limite de taxa
// ---------------------------------------------------------------------------------------

/// Regra do limite: no máximo `max` requisições em `period` s; `restrict` s de bloqueio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub max: u32,
    pub period: u32,
    pub restrict: u32,
}

/// "5:10:60,15:60:300" (limites) ou "1:10:0,..." (estado: hits:periodo:restante).
pub fn parse_rules(s: &str) -> Vec<Rule> {
    s.split(',')
        .filter_map(|r| {
            let mut p = r.trim().split(':');
            Some(Rule { max: p.next()?.parse().ok()?, period: p.next()?.parse().ok()?, restrict: p.next()?.parse().ok()? })
        })
        .collect()
}

/// Segundos a esperar antes da próxima requisição, dados limites e estado.
/// Margem de 1: com `hits + 1 >= max` já espera a janela inteira.
/// `Err(s)` = espera longa demais para valer a pena (janela de horas).
pub fn wait_needed(limits: &[Rule], state: &[Rule]) -> Result<u64, u64> {
    let mut wait = 0u64;
    for st in state {
        if st.restrict > 0 {
            wait = wait.max(st.restrict as u64);
        }
        if let Some(l) = limits.iter().find(|l| l.period == st.period) {
            if st.max + 1 >= l.max {
                wait = wait.max(l.period as u64);
            }
        }
    }
    if wait > MAX_WAIT_SECS { Err(wait) } else { Ok(wait) }
}

/// Callback chamado a cada segundo enquanto o cliente espera o limite (segundos restantes).
/// Devolve `false` para cancelar a espera (a consulta falha com "consulta cancelada").
pub type WaitHook = Box<dyn FnMut(u64) -> bool>;

struct Http {
    agent: ureq::Agent,
    last: HashMap<&'static str, Instant>,
    /// por categoria de endpoint: instante a partir do qual pode requisitar
    next_ok: HashMap<&'static str, Instant>,
    cookie: Option<String>,
    hook: Option<WaitHook>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Estado do limite compartilhado entre processos (overlay, CLI, conselheiro).
#[derive(Serialize, Deserialize, Default, Clone)]
struct RlEntry {
    /// Última linha `X-Rate-Limit-*-State` vista (informativo).
    state: String,
    /// Quando foi vista (ms desde a época).
    ts_ms: u64,
    /// Só pode requisitar a partir daqui (ms desde a época).
    until_ms: u64,
    /// Última linha `X-Rate-Limit-*` (limites) vista, no mesmo formato de `state`.
    #[serde(default)]
    limits: String,
}

/// Fração (0..1+) do limite mais cheio, dados limites e estado persistidos; hits cuja janela
/// já passou (`age_s` >= período) não contam. Puro, para testes.
pub fn load_of(state: &str, limits: &str, age_s: u64) -> f64 {
    let lim: Vec<Rule> = limits.split(';').flat_map(parse_rules).collect();
    let mut worst = 0.0f64;
    for st in state.split(';').flat_map(parse_rules) {
        if age_s >= st.period as u64 {
            continue;
        }
        let max = lim.iter().filter(|l| l.period == st.period).map(|l| l.max).min();
        if let Some(m) = max.filter(|m| *m > 0) {
            worst = worst.max(st.max as f64 / m as f64);
        }
    }
    worst
}

/// Quão perto do limite do servidor estamos (0..1), pelo estado gravado por qualquer processo
/// (`kind`: "search" ou "fetch"). 1,0 = bloqueado agora. Sem informação: 0.
pub fn rate_load(kind: &str) -> f64 {
    let Some(e) = rl_load().get(kind).cloned() else { return 0.0 };
    let now = now_ms();
    if e.until_ms > now {
        return 1.0;
    }
    load_of(&e.state, &e.limits, now.saturating_sub(e.ts_ms) / 1000)
}

fn rl_path() -> PathBuf {
    cache_dir().join("trade_ratelimit.json")
}

fn rl_load() -> HashMap<String, RlEntry> {
    std::fs::read(rl_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Escrita atômica (arquivo temporário + rename).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn rl_store(kind: &str, state: &str, limits: &str, until_ms: u64) {
    let mut m = rl_load();
    m.insert(kind.to_string(), RlEntry { state: state.to_string(), ts_ms: now_ms(), until_ms, limits: limits.to_string() });
    if let Ok(b) = serde_json::to_vec(&m) {
        let _ = write_atomic(&rl_path(), &b);
    }
}

impl Http {
    fn new() -> Result<Http> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .user_agent(USER_AGENT)
            .http_status_as_error(false)
            .build()
            .into();
        Ok(Http { agent, last: HashMap::new(), next_ok: HashMap::new(), cookie: poesessid().map(|s| format!("POESESSID={s}")), hook: None })
    }

    /// Dorme até `until`, avisando o hook (se houver) a cada segundo quando a espera é perceptível.
    fn wait_until(&mut self, until: Instant, announce: bool) -> Result<()> {
        let mut last_shown = u64::MAX;
        loop {
            let now = Instant::now();
            if until <= now {
                return Ok(());
            }
            let rem = until - now;
            if announce && rem > Duration::from_millis(400) {
                let secs = rem.as_millis().div_ceil(1000) as u64;
                if secs != last_shown {
                    last_shown = secs;
                    if let Some(h) = self.hook.as_mut() {
                        if !h(secs) {
                            bail!("consulta cancelada");
                        }
                    }
                }
            }
            std::thread::sleep(rem.min(Duration::from_millis(100)));
        }
    }

    /// Retorna (status, corpo, `Retry-After`). `kind` agrupa o limite ("search", "fetch", "static").
    fn send(&mut self, method: &str, url: &str, body: Option<&str>, kind: &'static str) -> Result<(u16, String, Option<u64>)> {
        for attempt in 0..2 {
            let now = Instant::now();
            let mut until = self.next_ok.get(kind).copied().unwrap_or(now);
            if let Some(l) = self.last.get(kind) {
                until = until.max(*l + MIN_GAP);
            }
            if kind != "static" {
                // Estado persistido por outro processo (ou por uma execução anterior).
                if let Some(e) = rl_load().get(kind) {
                    let nm = now_ms();
                    if e.until_ms > nm {
                        until = until.max(now + Duration::from_millis(e.until_ms - nm));
                    }
                }
            }
            if self.hook.is_none() && until > now + Duration::from_secs(MAX_WAIT_SECS) {
                let w = (until - now).as_secs();
                bail!("limite de requisições do trade: aguarde ~{w} s e tente de novo");
            }
            self.wait_until(until, kind != "static")?;
            self.last.insert(kind, Instant::now());
            let resp = match (method, body) {
                ("POST", Some(b)) => {
                    let mut r = self.agent.post(url).header("Content-Type", "application/json");
                    if let Some(c) = &self.cookie {
                        r = r.header("Cookie", c);
                    }
                    r.send(b)
                }
                _ => {
                    let mut r = self.agent.get(url);
                    if let Some(c) = &self.cookie {
                        r = r.header("Cookie", c);
                    }
                    r.call()
                }
            };
            let mut resp = resp.with_context(|| format!("{method} {}", url.split('?').next().unwrap_or(url)))?;
            let status = resp.status().as_u16();
            let hdr = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
            let retry_after = hdr("retry-after").and_then(|s| s.trim().parse::<u64>().ok());
            // Limites e estado por regra (Ip, Account, ...).
            if let (Some(rules), true) = (hdr("x-rate-limit-rules"), kind != "static") {
                let (mut limits, mut state) = (Vec::new(), Vec::new());
                let mut raw_state = Vec::new();
                let mut raw_limits = Vec::new();
                for r in rules.split(',') {
                    let r = r.trim().to_lowercase();
                    if let Some(l) = hdr(&format!("x-rate-limit-{r}")) {
                        limits.extend(parse_rules(&l));
                        raw_limits.push(l);
                    }
                    if let Some(s) = hdr(&format!("x-rate-limit-{r}-state")) {
                        state.extend(parse_rules(&s));
                        raw_state.push(s);
                    }
                }
                let raw = raw_state.join(";");
                let raw_lim = raw_limits.join(";");
                match wait_needed(&limits, &state) {
                    Ok(w) => {
                        self.next_ok.insert(kind, Instant::now() + Duration::from_secs(w));
                        rl_store(kind, &raw, &raw_lim, now_ms() + w * 1000);
                    }
                    Err(w) => {
                        rl_store(kind, &raw, &raw_lim, now_ms() + w * 1000);
                        bail!("limite de requisições do trade: aguarde ~{w} s e tente de novo")
                    }
                }
            }
            let text = resp.body_mut().with_config().limit(32 * 1024 * 1024).read_to_string()?;
            if status == 429 {
                let w = retry_after.unwrap_or(10);
                rl_store(kind, "429", "", now_ms() + (w + 1) * 1000);
                if w > MAX_WAIT_SECS || attempt == 1 {
                    bail!("limite de requisições do trade (429): aguarde {w} s");
                }
                self.next_ok.insert(kind, Instant::now() + Duration::from_secs(w + 1));
                continue;
            }
            return Ok((status, text, retry_after));
        }
        bail!("trade: sem resposta")
    }
}

/// POESESSID opcional: `config.local.toml` (raiz do repo) ou `%LOCALAPPDATA%\ExileCodex\config.toml`.
/// Nunca é registrado nem impresso.
fn poesessid() -> Option<String> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut add_up = |mut d: Option<&Path>| {
        while let Some(p) = d {
            files.push(p.join("config.local.toml"));
            d = p.parent();
        }
    };
    let cwd = std::env::current_dir().ok();
    add_up(cwd.as_deref());
    let exe = std::env::current_exe().ok();
    add_up(exe.as_deref().and_then(Path::parent));
    if let Some(p) = std::env::var_os("LOCALAPPDATA") {
        files.push(PathBuf::from(p).join("ExileCodex").join("config.toml"));
    }
    for f in files {
        if let Ok(t) = std::fs::read_to_string(&f) {
            for line in t.lines() {
                let Some((k, v)) = line.split_once('=') else { continue };
                if k.trim().eq_ignore_ascii_case("poesessid") {
                    let v = v.trim().trim_matches('"').trim_matches('\'').trim();
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------
// Estimativa
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Listing {
    pub amount: f64,
    pub currency: String,
    /// Preço em divine (se a moeda é conversível com as taxas dadas).
    pub divine: Option<f64>,
    pub indexed: Option<String>,
    pub seller_online: bool,
    /// Compra instantânea (`listing.fee` presente): preço real, nunca isca.
    #[serde(default)]
    pub instant: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradeEstimate {
    pub league: String,
    /// Anúncios que casam com a busca (total do servidor).
    pub total: u32,
    pub listings: Vec<Listing>,
    pub min_amount: Option<f64>,
    pub min_currency: Option<String>,
    pub min_divine: Option<f64>,
    /// Mediana dos `median_n` mais baratos (em divine).
    pub median_divine: Option<f64>,
    pub median_n: usize,
    pub matched: usize,
    pub unmatched: Vec<String>,
    pub ignored: usize,
    /// 0 = busca exata; 1 = sem base; 2 = sem base e mínimos menores.
    pub relaxed: u8,
    pub url: String,
    pub query: Value,
    pub warnings: Vec<String>,
    /// `Some(segundos)` quando veio do cache de resultados (idade do resultado).
    #[serde(default)]
    pub cached_age_secs: Option<u64>,
    /// Veio do cache de itens parecidos (mesma base, mesmos mods em faixas de ~10%), não deste item exato.
    #[serde(default)]
    pub similar: bool,
    /// Anúncios a exatamente 1 unidade de moeda não-divine (iscas de preço) deixados de fora de mín/mediana.
    #[serde(default)]
    pub baits: usize,
    /// Compra instantânea extrema (< 20% do seguinte) deixada de fora (0 ou 1).
    #[serde(default)]
    pub outliers: usize,
}

#[derive(Deserialize)]
struct SearchResp {
    id: String,
    #[serde(default)]
    result: Vec<String>,
    #[serde(default)]
    total: u32,
}
#[derive(Deserialize)]
struct FetchResp {
    #[serde(default)]
    result: Vec<Option<FetchItem>>,
}
#[derive(Deserialize)]
struct FetchItem {
    listing: ListingJ,
}
#[derive(Deserialize)]
struct ListingJ {
    indexed: Option<String>,
    fee: Option<u64>,
    price: Option<PriceJ>,
    account: Option<AccountJ>,
}
#[derive(Deserialize)]
struct PriceJ {
    amount: f64,
    currency: String,
}
#[derive(Deserialize)]
struct AccountJ {
    online: Option<Value>,
}

/// Preço de exatamente 1 unidade de uma moeda que não é divine: isca de preço (price-fixing).
pub fn is_bait(amount: f64, currency: &str) -> bool {
    (amount - 1.0).abs() < 1e-9 && !matches!(currency, "divine" | "mirror" | "perfect" | "greater")
}

fn is_bait_listing(l: &Listing) -> bool {
    !l.instant && is_bait(l.amount, &l.currency)
}

fn count_real(l: &[Listing]) -> usize {
    l.iter().filter(|x| !is_bait_listing(x)).count()
}

fn to_listings(fetched: Vec<FetchItem>, rates: &Rates) -> Vec<Listing> {
    fetched
        .into_iter()
        .filter_map(|f| {
            let p = f.listing.price?;
            let divine = rates.to_divine(p.amount, &p.currency);
            Some(Listing {
                amount: p.amount,
                currency: p.currency,
                divine,
                indexed: f.listing.indexed,
                seller_online: f.listing.account.and_then(|a| a.online).is_some_and(|o| !o.is_null()),
                instant: f.listing.fee.is_some(),
            })
        })
        .collect()
}

/// Resumo sem as iscas (1 unidade de moeda não-divine em anúncio por sussurro; só filtra se sobrarem
/// ao menos 3 reais, senão usa todos). Compra instantânea nunca é isca.
#[derive(Debug, PartialEq)]
pub struct Summary {
    /// Iscas deixadas de fora.
    pub baits: usize,
    /// Compra instantânea muito abaixo do seguinte (< 20%): descartada como valor extremo (0 ou 1).
    pub outliers: usize,
    /// Índice do anúncio mais barato considerado.
    pub first: Option<usize>,
    pub median_divine: Option<f64>,
    pub median_n: usize,
}

pub fn summarize(listings: &[Listing], median_n: usize) -> Summary {
    let real = count_real(listings);
    let filter = real >= 3 && real < listings.len();
    let mut used: Vec<usize> = (0..listings.len()).filter(|&i| !filter || !is_bait_listing(&listings[i])).collect();
    // Compra instantânea é preço real; só um valor único e extremo (< 20% do seguinte) sai, e é informado.
    let mut outliers = 0;
    if used.len() >= 3 && listings[used[0]].instant {
        if let (Some(a), Some(b)) = (listings[used[0]].divine, listings[used[1]].divine) {
            if a < 0.2 * b {
                used.remove(0);
                outliers = 1;
            }
        }
    }
    let mut head: Vec<f64> = used.iter().take(median_n.max(1)).filter_map(|&i| listings[i].divine).collect();
    let n = head.len();
    Summary { baits: if filter { listings.len() - real } else { 0 }, outliers, first: used.first().copied(), median_divine: median(&mut head), median_n: n }
}

fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

/// Cache de resultados do trade: LRU em memória + arquivo em disco (compartilhado entre processos).
#[derive(Serialize, Deserialize, Clone)]
struct CacheEntry {
    key: String,
    ts: u64,
    est: TradeEstimate,
}

struct ResultCache {
    /// Mais antigo na frente; o mais recentemente usado vai para o fim.
    entries: VecDeque<CacheEntry>,
    path: PathBuf,
    /// mtime do arquivo na última leitura (para recarregar só se outro processo gravou).
    seen_mtime: Option<SystemTime>,
}

fn results_path() -> PathBuf {
    cache_dir().join("trade_results.json")
}

fn hash64(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Chave do resultado: hash da consulta planejada + liga + parâmetros que mudam o desfecho.
fn result_key(query: &Value, league: &str, opts: &TradeOpts) -> String {
    hash64(&format!("{league}\0{}\0{}:{}:{}", query, opts.fetch_n, opts.median_n, opts.relax))
}

/// Faixa multiplicativa de ~10%: valores na mesma faixa geram o mesmo número.
fn bucket(v: f64) -> String {
    if v == 0.0 || !v.is_finite() {
        return "0".into();
    }
    let b = (v.abs().ln() / 1.1f64.ln()).floor() as i64;
    if v < 0.0 { format!("-{b}") } else { b.to_string() }
}

/// Chave de "item parecido": base em inglês + categoria/classe + ids dos stats casados (ordenados)
/// com os limites do filtro arredondados para baixo em faixas de ~10%. Dois itens com a mesma chave
/// reaproveitam o resultado em cache. `None` se não há mod casado (a chave exata já cobre esse caso).
pub fn similar_key(plan: &Plan, item: &Item, league: &str, opts: &TradeOpts) -> Option<String> {
    if plan.matched.is_empty() || !matches!(item.rarity, Rarity::Magic | Rarity::Rare) {
        return None;
    }
    let mut stats: Vec<String> = plan
        .matched
        .iter()
        .map(|m| format!("{}={}/{}", m.id, m.min.map(bucket).unwrap_or_default(), m.max.map(bucket).unwrap_or_default()))
        .collect();
    stats.sort();
    let base = plan.type_en.as_deref().unwrap_or("");
    let class = plan.category.clone().unwrap_or_else(|| item.item_class.to_lowercase());
    Some(hash64(&format!(
        "sim\0{league}\0{base}\0{class}\0{:?}\0{}\0{}\0{}:{}:{}",
        item.rarity,
        item.flags.corrupted,
        stats.join(";"),
        opts.fetch_n,
        opts.median_n,
        opts.relax
    )))
}

impl ResultCache {
    fn load(path: PathBuf) -> ResultCache {
        let mut c = ResultCache { entries: VecDeque::new(), path, seen_mtime: None };
        c.reload();
        c
    }

    fn mtime(&self) -> Option<SystemTime> {
        std::fs::metadata(&self.path).and_then(|m| m.modified()).ok()
    }

    /// Mescla o que está no disco (outro processo pode ter gravado).
    fn reload(&mut self) {
        let mt = self.mtime();
        self.seen_mtime = mt;
        let Ok(bytes) = std::fs::read(&self.path) else { return };
        let Ok(disk) = serde_json::from_slice::<Vec<CacheEntry>>(&bytes) else { return };
        let now = now_secs();
        for e in disk {
            if now.saturating_sub(e.ts) > RESULT_TTL_SECS {
                continue;
            }
            match self.entries.iter().position(|x| x.key == e.key) {
                Some(i) => {
                    if self.entries[i].ts < e.ts {
                        self.entries[i] = e;
                    }
                }
                None => self.entries.push_back(e),
            }
        }
        while self.entries.len() > RESULT_MAX {
            self.entries.pop_front();
        }
    }

    fn get(&mut self, key: &str) -> Option<TradeEstimate> {
        let now = now_secs();
        let mut pos = self.entries.iter().position(|e| e.key == key);
        if pos.is_none() && self.mtime() != self.seen_mtime {
            self.reload();
            pos = self.entries.iter().position(|e| e.key == key);
        }
        let i = pos?;
        let e = self.entries.remove(i)?;
        if now.saturating_sub(e.ts) > RESULT_TTL_SECS {
            return None;
        }
        let mut est = e.est.clone();
        est.cached_age_secs = Some(now.saturating_sub(e.ts));
        self.entries.push_back(e);
        Some(est)
    }

    fn put(&mut self, keys: &[String], est: &TradeEstimate) {
        let mut est = est.clone();
        est.cached_age_secs = None;
        est.similar = false;
        for key in keys {
            self.entries.retain(|e| &e.key != key);
            self.entries.push_back(CacheEntry { key: key.clone(), ts: now_secs(), est: est.clone() });
        }
        while self.entries.len() > RESULT_MAX {
            self.entries.pop_front();
        }
        // Junta com o que outro processo gravou antes de sobrescrever.
        if self.mtime() != self.seen_mtime {
            self.reload();
        }
        if let Ok(b) = serde_json::to_vec(&self.entries) {
            if write_atomic(&self.path, &b).is_ok() {
                self.seen_mtime = self.mtime();
            }
        }
    }
}

/// Cliente reutilizável (o overlay mantém um vivo: stats em memória e estado do limite).
/// Recebe o JSON bruto de cada anúncio baixado (`result[i]` do /fetch: item + listing), para
/// alimentar modelos locais de preço. Roda na thread da consulta: seja rápido.
pub trait ListingSink: Send {
    fn record(&self, league: &str, item_class: Option<&str>, raw_listing_json: &Value);
}

pub struct TradeClient {
    http: Http,
    cache: ResultCache,
    sink: Option<Box<dyn ListingSink>>,
    pub stats: StatDb,
}

impl TradeClient {
    pub fn new(lang: Lang) -> Result<TradeClient> {
        let code = match lang {
            Lang::PtBr => "pt",
            Lang::En => "en",
        };
        Ok(TradeClient { http: Http::new()?, cache: ResultCache::load(results_path()), sink: None, stats: StatDb::load_or_fetch(code)? })
    }

    pub fn with_stats(stats: StatDb) -> Result<TradeClient> {
        Ok(TradeClient { http: Http::new()?, cache: ResultCache::load(results_path()), sink: None, stats })
    }

    /// Define (ou remove) o destino dos anúncios baixados; `record` é chamado a cada /fetch, uma vez por anúncio.
    pub fn set_listing_sink(&mut self, sink: Box<dyn ListingSink>) {
        self.sink = Some(sink);
    }

    /// Define (ou remove) o aviso de espera do limite de requisições. O hook recebe os segundos
    /// restantes uma vez por segundo e devolve `false` para cancelar a consulta.
    pub fn set_wait_hook(&mut self, hook: Option<WaitHook>) {
        self.http.hook = hook;
    }

    fn search(&mut self, league: &str, query: &Value) -> Result<SearchResp> {
        let url = format!("{API}/search/poe2/{}", enc_league(league));
        let (st, body, _) = self.http.send("POST", &url, Some(&query.to_string()), "search")?;
        if st != 200 {
            let msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.pointer("/error/message").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| body.chars().take(200).collect());
            bail!("busca no trade: HTTP {st}: {msg}");
        }
        serde_json::from_str(&body).context("resposta de busca inválida")
    }

    fn fetch(&mut self, ids: &[String], query_id: &str, league: &str, class: Option<&str>) -> Result<Vec<FetchItem>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{API}/fetch/{}?query={query_id}", ids.join(","));
        let (st, body, _) = self.http.send("GET", &url, None, "fetch")?;
        if st != 200 {
            bail!("fetch no trade: HTTP {st}: {}", body.chars().take(200).collect::<String>());
        }
        if let Some(sink) = &self.sink {
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                if let Some(arr) = v.get("result").and_then(Value::as_array) {
                    for raw in arr.iter().filter(|r| !r.is_null()) {
                        sink.record(league, class, raw);
                    }
                }
            }
        }
        let r: FetchResp = serde_json::from_str(&body).context("resposta de fetch inválida")?;
        Ok(r.result.into_iter().flatten().collect())
    }

    /// Busca de coleta de dados (sem cache de resultados): baixa até `n` anúncios a partir do
    /// `skip`-ésimo da busca e os entrega ao destino (`set_listing_sink`). Devolve (total no
    /// servidor, anúncios baixados).
    pub fn seed_search(&mut self, league: &str, query: &Value, class: Option<&str>, skip: usize, n: usize) -> Result<(u32, usize)> {
        let sr = self.search(league, query)?;
        let ids: Vec<String> = sr.result.iter().skip(skip).take(n.clamp(1, 10)).cloned().collect();
        let got = self.fetch(&ids, &sr.id, league, class)?;
        Ok((sr.total, got.len()))
    }

    /// Precifica o item. Resultado em cache (30 min) volta sem rede; senão faz 1 busca + 1 fetch
    /// (até 3 buscas se `relax` e houver poucos anúncios).
    pub fn price(&mut self, item: &Item, names: Option<&NameMap>, league: &str, opts: &TradeOpts) -> Result<TradeEstimate> {
        let p0 = plan(item, names, &self.stats, opts, 0)?;
        let key = result_key(&p0.query, league, opts);
        if !opts.fresh {
            if let Some(hit) = self.cache.get(&key) {
                return Ok(hit);
            }
        }
        let sim = similar_key(&p0, item, league, opts);
        if let (false, Some(sk)) = (opts.fresh, &sim) {
            if let Some(mut hit) = self.cache.get(sk) {
                hit.similar = true;
                return Ok(hit);
            }
        }
        let est = self.price_net(item, names, league, opts, p0)?;
        let mut keys = vec![key];
        keys.extend(sim);
        self.cache.put(&keys, &est);
        Ok(est)
    }

    fn price_net(&mut self, item: &Item, names: Option<&NameMap>, league: &str, opts: &TradeOpts, p0: Plan) -> Result<TradeEstimate> {
        let mut level = 0u8;
        let (mut pl, mut sr) = {
            let s = self.search(league, &p0.query)?;
            (p0, s)
        };
        // Sem mods casados ou sem categoria, afrouxar não muda nada.
        let base_only = item.rarity == Rarity::Normal;
        let can_relax = opts.relax
            && pl.type_en.is_some()
            && (base_only || (pl.category.is_some() && !pl.matched.is_empty()));
        let max_level = if base_only { 1 } else { 2 };
        while can_relax && sr.total < 3 && level < max_level {
            level += 1;
            let p = plan(item, names, &self.stats, opts, level)?;
            let s = self.search(league, &p.query)?;
            // Só aceita se trouxe mais anúncios.
            if s.total > sr.total {
                pl = p;
                sr = s;
            } else {
                level -= 1;
                break;
            }
        }
        let n = opts.fetch_n.clamp(1, 10);
        let ids: Vec<String> = sr.result.iter().take(n).cloned().collect();
        let fetched = self.fetch(&ids, &sr.id, league, pl.category.as_deref())?;
        let rates = opts.rates.clone().unwrap_or_default();
        let mut listings = to_listings(fetched, &rates);
        // Anúncios "baratos" a 1 unidade são iscas: se os 10 primeiros quase só têm isso, baixa mais 10.
        let want_real = opts.median_n.max(3);
        if n == 10 && sr.result.len() > 10 && count_real(&listings) < want_real && listings.iter().any(is_bait_listing) {
            let more: Vec<String> = sr.result.iter().skip(10).take(10).cloned().collect();
            let extra = self.fetch(&more, &sr.id, league, pl.category.as_deref())?;
            listings.extend(to_listings(extra, &rates));
        }
        let sm = summarize(&listings, opts.median_n);
        let first = sm.first.and_then(|i| listings.get(i));
        let mut warnings = pl.warnings.clone();
        if listings.iter().any(|l| l.divine.is_none()) {
            warnings.push("há preços em moeda sem taxa conhecida (fora da mediana)".into());
        }
        Ok(TradeEstimate {
            league: league.to_string(),
            total: sr.total,
            min_amount: first.map(|l| l.amount),
            min_currency: first.map(|l| l.currency.clone()),
            min_divine: first.and_then(|l| l.divine),
            median_divine: sm.median_divine,
            median_n: sm.median_n,
            matched: pl.matched.len(),
            unmatched: pl.unmatched.clone(),
            ignored: pl.ignored,
            relaxed: level,
            url: search_url(league, &sr.id),
            query: pl.query,
            listings,
            warnings,
            cached_age_secs: None,
            similar: false,
            baits: sm.baits,
            outliers: sm.outliers,
        })
    }
}

/// Atalho: precifica um item (carrega stats do cache, 1 busca + 1 fetch). Preços só em divine
/// são normalizados; use `TradeClient::price` com `TradeOpts::rates` para exalted/chaos.
pub fn price_item(item: &Item, names: Option<&NameMap>, league: &str) -> Result<TradeEstimate> {
    price_item_with(item, names, league, &TradeOpts::default())
}

pub fn price_item_with(item: &Item, names: Option<&NameMap>, league: &str, opts: &TradeOpts) -> Result<TradeEstimate> {
    TradeClient::new(item.lang)?.price(item, names, league, opts)
}

/// URL de busca sem rede (id stateless); só precisa do cache de stats.
pub fn url_for(item: &Item, names: Option<&NameMap>, stats: &StatDb, league: &str, opts: &TradeOpts) -> Result<(String, Plan)> {
    let p = plan(item, names, stats, opts, 0)?;
    let url = search_url(league, &query_id(&p.query));
    Ok((url, p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_and_wait() {
        let l = parse_rules("5:10:60,15:60:300,30:300:1800,600:21600:3600");
        assert_eq!(l[0], Rule { max: 5, period: 10, restrict: 60 });
        let ok = parse_rules("1:10:0,1:60:0,1:300:0,1:21600:0");
        assert_eq!(wait_needed(&l, &ok), Ok(0));
        let near = parse_rules("4:10:0,4:60:0,4:300:0,4:21600:0");
        assert_eq!(wait_needed(&l, &near), Ok(10));
        let banned = parse_rules("6:10:45,6:60:0");
        assert_eq!(wait_needed(&l, &banned), Ok(45));
        let long = parse_rules("599:21600:0");
        assert!(wait_needed(&l, &long).is_err());
    }

    #[test]
    fn gzip_roundtrip_header() {
        let g = gzip_stored(b"{\"a\":1}");
        assert_eq!(&g[..3], &[0x1f, 0x8b, 8]);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(base64url(b"abc"), "YWJj");
        assert_eq!(base64url(b"ab"), "YWI");
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn plan_with(base: &str, mods: &[(&str, f64)]) -> Plan {
        Plan {
            query: Value::Null,
            matched: mods.iter().map(|(id, v)| MatchedMod { text: String::new(), id: id.to_string(), min: Some(*v), max: None }).collect(),
            unmatched: vec![],
            ignored: 0,
            type_en: Some(base.into()),
            category: Some("weapon.dagger".into()),
            warnings: vec![],
        }
    }

    #[test]
    fn similar_key_buckets() {
        let it = crate::item::parse(include_str!("../tests/fixtures/items/rare_advanced.txt")).unwrap();
        let o = TradeOpts::default();
        let k = |p: &Plan| similar_key(p, &it, "L", &o);
        let a = k(&plan_with("Glass Shank", &[("explicit.stat_1", 47.0), ("explicit.stat_2", 30.0)]));
        // Valores ~3% maiores e mods em outra ordem: mesma chave.
        let b = k(&plan_with("Glass Shank", &[("explicit.stat_2", 30.5), ("explicit.stat_1", 48.0)]));
        assert!(a.is_some());
        assert_eq!(a, b);
        // Valor bem diferente, base diferente ou mod diferente: chaves diferentes.
        assert_ne!(a, k(&plan_with("Glass Shank", &[("explicit.stat_1", 70.0), ("explicit.stat_2", 30.0)])));
        assert_ne!(a, k(&plan_with("Stone Knife", &[("explicit.stat_1", 47.0), ("explicit.stat_2", 30.0)])));
        assert_ne!(a, k(&plan_with("Glass Shank", &[("explicit.stat_1", 47.0), ("explicit.stat_3", 30.0)])));
        // Sem mods casados não há chave de parecido.
        assert_eq!(k(&plan_with("Glass Shank", &[])), None);
    }

    #[test]
    fn similar_entries_share_result() {
        let dir = std::env::temp_dir().join(format!("exc_sim_test_{}", std::process::id()));
        let mut c = ResultCache::load(dir.join("r.json"));
        c.put(&["exact".to_string(), "sim".to_string()], &est());
        assert!(c.get("exact").is_some());
        assert!(c.get("sim").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn est() -> TradeEstimate {
        TradeEstimate {
            league: "L".into(), total: 1, listings: vec![], min_amount: None, min_currency: None, min_divine: None,
            median_divine: None, median_n: 0, matched: 0, unmatched: vec![], ignored: 0, relaxed: 0, url: String::new(),
            query: Value::Null, warnings: vec![], cached_age_secs: None, similar: false, baits: 0, outliers: 0,
        }
    }

    #[test]
    fn lru_ttl_and_persist() {
        let dir = std::env::temp_dir().join(format!("exc_cache_test_{}", std::process::id()));
        let path = dir.join("r.json");
        let mut c = ResultCache::load(path.clone());
        for i in 0..(RESULT_MAX + 5) {
            c.entries.push_back(CacheEntry { key: format!("k{i}"), ts: now_secs(), est: est() });
        }
        c.put(&["new".to_string()], &est());
        assert_eq!(c.entries.len(), RESULT_MAX);
        assert!(c.get("k0").is_none());
        let hit = c.get("new").unwrap();
        assert_eq!(hit.cached_age_secs, Some(0));
        // persistido: outro "processo" enxerga
        let mut c2 = ResultCache::load(path);
        assert!(c2.get("new").is_some());
        // expirado
        c2.entries.push_back(CacheEntry { key: "old".into(), ts: now_secs() - RESULT_TTL_SECS - 5, est: est() });
        assert!(c2.get("old").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod bait_tests {
    use super::*;

    fn l(amount: f64, cur: &str, div: f64) -> Listing {
        Listing { amount, currency: cur.into(), divine: Some(div), indexed: None, seller_online: true, instant: false }
    }

    #[test]
    fn bait_is_one_unit_of_non_divine() {
        assert!(is_bait(1.0, "exalted"));
        assert!(is_bait(1.0, "regal"));
        assert!(!is_bait(1.0, "divine"));
        assert!(!is_bait(1.0, "mirror"));
        assert!(!is_bait(2.0, "exalted"));
        assert!(!is_bait(1.5, "exalted"));
    }

    #[test]
    fn median_skips_baits_when_enough_real() {
        // 6 iscas a 1 ex (0,005 div) e 5 reais.
        let mut v: Vec<Listing> = (0..6).map(|_| l(1.0, "exalted", 0.005)).collect();
        v.extend([l(10.0, "exalted", 0.05), l(12.0, "exalted", 0.06), l(15.0, "exalted", 0.075), l(20.0, "exalted", 0.1), l(30.0, "exalted", 0.15)]);
        let s = summarize(&v, 5);
        assert_eq!(s.baits, 6);
        assert_eq!(s.first, Some(6));
        assert_eq!(s.median_n, 5);
        assert_eq!(s.median_divine, Some(0.075));
        assert_eq!(count_real(&v), 5);
    }

    #[test]
    fn keeps_everything_with_fewer_than_three_real() {
        let mut v: Vec<Listing> = (0..8).map(|_| l(1.0, "exalted", 0.005)).collect();
        v.extend([l(10.0, "exalted", 0.05), l(12.0, "exalted", 0.06)]);
        let s = summarize(&v, 5);
        assert_eq!(s.baits, 0);
        assert_eq!(s.first, Some(0));
        assert_eq!(s.median_divine, Some(0.005));
        // sem iscas: tudo igual a antes
        let clean = vec![l(2.0, "exalted", 0.01), l(3.0, "exalted", 0.015), l(4.0, "exalted", 0.02)];
        let s = summarize(&clean, 5);
        assert_eq!((s.baits, s.first, s.median_divine), (0, Some(0), Some(0.015)));
    }

    #[test]
    fn rate_load_decays_with_window() {
        let lim = "5:10:60,15:60:300,30:300:1800";
        assert_eq!(load_of("1:10:0,1:60:0", lim, 0), 0.2);
        assert!((load_of("1:10:0,9:60:0", lim, 5) - 0.6).abs() < 1e-9);
        // a janela de 10 s já passou: só conta a de 60 s
        assert!((load_of("4:10:0,9:60:0", lim, 20) - 0.6).abs() < 1e-9);
        assert_eq!(load_of("4:10:0", lim, 20), 0.0);
        assert_eq!(load_of("", lim, 0), 0.0);
    }
}

#[cfg(test)]
mod instant_tests {
    use super::*;

    fn l(amount: f64, div: f64, instant: bool) -> Listing {
        Listing { amount, currency: "exalted".into(), divine: Some(div), indexed: None, seller_online: true, instant }
    }

    #[test]
    fn instant_buyout_is_never_bait() {
        // Compra instantânea a 1 ex é preço real: nada é descartado como isca.
        let v: Vec<Listing> = [1.0, 1.0, 1.5, 2.0, 3.0].iter().map(|&a| l(a, a / 200.0, true)).collect();
        let s = summarize(&v, 5);
        assert_eq!((s.baits, s.outliers, s.first), (0, 0, Some(0)));
        assert_eq!(s.median_divine, Some(1.5 / 200.0));
        // Mistura: só o sussurro a 1 ex é isca.
        let mut m = vec![l(1.0, 0.005, false), l(1.0, 0.005, true)];
        m.extend([l(3.0, 0.015, false), l(4.0, 0.02, false), l(5.0, 0.025, true)]);
        let s = summarize(&m, 5);
        assert_eq!(s.baits, 1);
        assert_eq!(s.first, Some(1));
    }

    #[test]
    fn single_extreme_instant_outlier_is_trimmed_and_reported() {
        let v = vec![l(1.0, 0.001, true), l(10.0, 0.05, true), l(11.0, 0.055, true), l(12.0, 0.06, true)];
        let s = summarize(&v, 5);
        assert_eq!(s.outliers, 1);
        assert_eq!(s.first, Some(1));
        assert_eq!(s.median_n, 3);
        // 1 ex seguido de 2 ex (>= 20%): é o preço de mercado.
        let ok = vec![l(1.0, 0.005, true), l(2.0, 0.01, true), l(3.0, 0.015, true)];
        assert_eq!(summarize(&ok, 5).outliers, 0);
    }
}

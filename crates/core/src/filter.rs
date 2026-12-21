//! Geração de `.filter`: parte do filtro do NeverSink (PoE2) e reescreve os tiers
//! de moedas, fragmentos, essências etc. e de únicos com os preços do cache,
//! além de inserir um bloco de destaque para a build.
//! Subcomando `exc filter`. Dono: agente da frente filter.
//!
//! Princípios: toda linha do arquivo original é mantida literalmente; só as linhas
//! `BaseType` de blocos de tier reordenáveis são reescritas, e só quando o conjunto muda.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::economy::PriceCache;

pub const REPO: &str = "NeverSinkDev/NeverSink-Filter-for-PoE2";
const USER_AGENT: &str = "ExileCodex/0.1 (filter)";
const STRICT_NAMES: [&str; 7] =
    ["0-SOFT", "1-REGULAR", "2-SEMI-STRICT", "3-STRICT", "4-VERY-STRICT", "5-UBER-STRICT", "6-UBER-PLUS-STRICT"];
/// Padrão: 2 (SEMI-STRICT). Esconde o lixo do endgame sem esconder o que a campanha precisa.
pub const DEFAULT_STRICTNESS: u8 = 2;

/// Palavras-chave válidas de um filtro do PoE2 (blocos, condições e ações).
pub const KNOWN_KEYWORDS: &[&str] = &[
    "Show", "Hide", "Minimal", "Continue", "Import",
    // condições
    "Class", "BaseType", "Rarity", "ItemLevel", "DropLevel", "AreaLevel", "Quality", "Sockets",
    "LinkedSockets", "SocketGroup", "Height", "Width", "StackSize", "GemLevel", "Identified",
    "Corrupted", "Mirrored", "TwiceCorrupted", "HasExplicitMod", "HasImplicitMod", "HasEnchantment",
    "AnyEnchantment", "BaseArmour", "BaseEvasion", "BaseEnergyShield", "BaseWard", "BaseDefencePercentile",
    "WaystoneTier", "UnidentifiedItemTier", "HasVaalUniqueMod", "IsVaalUnique", "FracturedItem",
    "SynthesisedItem", "Replica", "Scourged", "HasSearingExarchImplicit", "HasEaterOfWorldsImplicit",
    "EnchantmentPassiveNode", "EnchantmentPassiveNum", "ArchnemesisMod", "CorruptedMods",
    "Mods", "MapTier", "ElderMap", "ShapedMap", "BlightedMap", "UberBlightedMap", "ElderItem",
    "ShaperItem", "HasInfluence", "ZanaMemory", "TransfiguredGem", "AlternateQuality", "GemQualityType",
    "Prophecy", "HasCruciblePassiveTree", "Rune", "RuneSockets", "RequiresPassiveNode", "AlwaysShow",
    // ações
    "SetFontSize", "SetTextColor", "SetBorderColor", "SetBackgroundColor", "PlayAlertSound",
    "PlayAlertSoundPositional", "CustomAlertSound", "CustomAlertSoundOptional", "DisableDropSound",
    "EnableDropSound", "DisableDropSoundIfAlertSound", "EnableDropSoundIfAlertSound", "MinimapIcon",
    "PlayEffect", "SetAlertSound", "Hide", "AlwaysHide", "SetFont",
];

// ---------------------------------------------------------------- opções

/// Limites mínimos em exalted. Posição = tier na escala s,a,b,c,d (o último tier da
/// família fica com tudo o que sobra). Derivados da ordem de tiers do NeverSink.
#[derive(Debug, Clone)]
pub struct FilterOptions {
    /// Bases em inglês que a build quer (sempre destacadas).
    pub build_bases: Vec<String>,
    /// Nomes de únicos em inglês que a build quer (destaca o nome e a base).
    pub build_uniques: Vec<String>,
    /// Qualquer item de cache (não único) valendo pelo menos isto em exalted ganha destaque
    /// de preço alto. `<= 0` desliga.
    pub min_exalted_show: f64,
    /// `ItemLevel >= N` para o destaque das bases da build (opcional).
    pub build_min_ilvl: Option<u32>,
    /// Moedas e afins: mínimos em exalted para s, a, b, c, d (e = o resto).
    pub currency_bands_ex: [f64; 5],
    /// Únicos (maior preço de qualquer único da base): t1, t2, t3 (hideable = o resto).
    pub unique_bands_ex: [f64; 3],
    /// Preço mínimo (divine) de um único para ele entrar no cálculo (filtra anúncios isolados).
    pub unique_min_listings: u32,
}

impl Default for FilterOptions {
    fn default() -> Self {
        FilterOptions {
            build_bases: vec![],
            build_uniques: vec![],
            min_exalted_show: 900.0,
            build_min_ilvl: None,
            currency_bands_ex: [250.0, 30.0, 8.0, 2.5, 0.8],
            unique_bands_ex: [300.0, 60.0, 15.0],
            unique_min_listings: 2,
        }
    }
}

// ---------------------------------------------------------------- parse

#[derive(Debug, Clone)]
struct Block {
    /// Índice da linha de cabeçalho (Show/Hide/Minimal).
    start: usize,
    /// Fim exclusivo.
    end: usize,
    kind: String,
    /// `$type->...` completo (sem o prefixo).
    ty: String,
    tier: String,
    class_line: Option<usize>,
    base_line: Option<usize>,
}

/// Filtro lido: linhas literais (com terminador) e os blocos indexados.
#[derive(Debug, Clone)]
pub struct FilterFile {
    lines: Vec<String>,
    blocks: Vec<Block>,
    bom: bool,
    crlf: bool,
}

fn first_word(line: &str) -> &str {
    line.trim_start().split(|c: char| c.is_whitespace() || c == '#').next().unwrap_or("")
}

fn tag<'a>(head: &'a str, key: &str) -> &'a str {
    match head.find(key) {
        Some(i) => {
            let r = &head[i + key.len()..];
            r.split_whitespace().next().unwrap_or("")
        }
        None => "",
    }
}

impl FilterFile {
    pub fn parse(text: &str) -> FilterFile {
        let (bom, text) = match text.strip_prefix('\u{feff}') {
            Some(t) => (true, t),
            None => (false, text),
        };
        let crlf = text.contains("\r\n");
        let lines: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
        let mut starts = vec![];
        for (i, l) in lines.iter().enumerate() {
            if !l.starts_with([' ', '\t', '#', '\r', '\n']) {
                let w = first_word(l);
                if matches!(w, "Show" | "Hide" | "Minimal") {
                    starts.push(i);
                }
            }
        }
        let mut blocks = Vec::with_capacity(starts.len());
        for (n, &s) in starts.iter().enumerate() {
            let end = starts.get(n + 1).copied().unwrap_or(lines.len());
            let head = &lines[s];
            let mut b = Block {
                start: s,
                end,
                kind: first_word(head).to_string(),
                ty: tag(head, "$type->").to_string(),
                tier: tag(head, "$tier->").to_string(),
                class_line: None,
                base_line: None,
            };
            for (i, l) in lines.iter().enumerate().take(end).skip(s + 1) {
                match first_word(l) {
                    "Class" if b.class_line.is_none() => b.class_line = Some(i),
                    "BaseType" if b.base_line.is_none() => b.base_line = Some(i),
                    _ => {}
                }
            }
            blocks.push(b);
        }
        FilterFile { lines, blocks, bom, crlf }
    }

    pub fn to_text(&self) -> String {
        let mut s = String::with_capacity(self.lines.iter().map(String::len).sum::<usize>() + 3);
        if self.bom {
            s.push('\u{feff}');
        }
        for l in &self.lines {
            s.push_str(l);
        }
        s
    }

    pub fn show_count(&self) -> usize {
        self.blocks.iter().filter(|b| b.kind == "Show").count()
    }
    pub fn hide_count(&self) -> usize {
        self.blocks.iter().filter(|b| b.kind == "Hide").count()
    }
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Versão declarada no cabeçalho (`# VERSION:  1.0.1a`).
    pub fn version(&self) -> Option<String> {
        self.lines.iter().take(20).find_map(|l| l.strip_prefix("# VERSION:").map(|v| v.trim().to_string()))
    }

    /// Palavras-chave (primeiro token de cada linha não comentada e não vazia).
    pub fn keywords(&self) -> HashSet<String> {
        let mut set = HashSet::new();
        for l in &self.lines {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            set.insert(first_word(t).to_string());
        }
        set
    }

    fn ending(&self) -> &'static str {
        if self.crlf { "\r\n" } else { "\n" }
    }
}

/// Lê os nomes entre aspas de uma linha `BaseType == "A" "B"`.
fn parse_names(line: &str) -> Option<Vec<String>> {
    let mut parts = line.split('"');
    parts.next()?; // antes da primeira aspa
    let mut out = vec![];
    let mut inside = true;
    for p in parts {
        if inside {
            out.push(p.to_string());
        }
        inside = !inside;
    }
    if !inside {
        // aspas desbalanceadas
        return None;
    }
    Some(out)
}

fn format_base_line(old: &str, names: &[String], ending: &str) -> String {
    let indent: String = old.chars().take_while(|c| c.is_whitespace()).collect();
    let mut s = format!("{indent}BaseType ==");
    for n in names {
        s.push_str(" \"");
        s.push_str(n);
        s.push('"');
    }
    s.push_str(ending);
    s
}

// ---------------------------------------------------------------- retier

struct Family {
    /// `$type->` exato.
    ty: &'static str,
    /// Tiers do melhor ao pior; o índice na escala geral (s=0,a=1,b=2,c=3,d=4).
    tiers: &'static [(&'static str, usize)],
    /// Tiers só de origem (itens com preço alto saem deles; nada entra).
    source_only: &'static [&'static str],
}

const CUR: &[(&str, usize)] = &[("s", 0), ("a", 1), ("b", 2), ("c", 3), ("d", 4), ("e", 5)];
const FAMILIES: &[Family] = &[
    Family { ty: "currency", tiers: CUR, source_only: &["exhide"] },
    Family { ty: "currency->emotions", tiers: CUR, source_only: &["exhide"] },
    Family { ty: "currency->catalysts", tiers: &[("s", 0), ("a", 1), ("b", 2), ("c", 3)], source_only: &["exhide"] },
    Family { ty: "currency->essence", tiers: &[("a", 1), ("b", 2), ("c", 3), ("d", 4)], source_only: &["exhide"] },
    Family { ty: "currency->omen", tiers: &[("s", 0), ("a", 1), ("b", 2), ("c", 3), ("d", 4)], source_only: &["exhide"] },
    Family { ty: "fragments->generic", tiers: &[("a", 1), ("b", 2)], source_only: &["exhide"] },
    Family { ty: "gems->lineage", tiers: &[("s", 0), ("a", 1), ("b", 2), ("c", 3)], source_only: &[] },
];

/// Categorias do poe.ninja que são únicos.
fn is_unique_cat(c: &str) -> bool {
    c.starts_with("Unique")
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Moves {
    pub currency_like: usize,
    pub uniques: usize,
    /// Bases de únicos acrescentadas (não estavam em nenhum bloco de únicos).
    pub uniques_added: usize,
    pub blocks_rewritten: usize,
    /// Todas as trocas, "nome: de -> para".
    #[serde(skip)]
    pub log: Vec<String>,
    /// Famílias puladas por estrutura inesperada.
    pub skipped_families: usize,
}

impl Moves {
    pub fn total(&self) -> usize {
        self.currency_like + self.uniques
    }
}

fn pick_tier(price_ex: f64, tiers: &[(&'static str, usize)], bands: &[f64; 5]) -> &'static str {
    for (i, (name, idx)) in tiers.iter().enumerate() {
        let last = i + 1 == tiers.len();
        if last || price_ex >= bands[*idx] {
            return name;
        }
    }
    tiers[tiers.len() - 1].0
}

struct Edit {
    block: usize,
    names: Vec<String>,
}

fn sorted_names(mut v: Vec<String>) -> Vec<String> {
    v.sort_by_key(|a| a.to_lowercase());
    v.dedup();
    v
}

/// Reordena `names` por origem; devolve os novos conjuntos por bloco e quantos mudaram.
fn apply_edits(f: &mut FilterFile, edits: Vec<Edit>) -> usize {
    let ending = f.ending();
    let mut n = 0;
    for e in edits {
        let bi = f.blocks[e.block].base_line.expect("base_line");
        let names = if e.names.is_empty() { vec!["ExileCodex (vazio)".to_string()] } else { e.names };
        f.lines[bi] = format_base_line(&f.lines[bi], &names, ending);
        n += 1;
    }
    n
}

pub fn retier(f: &mut FilterFile, cache: &PriceCache, opt: &FilterOptions) -> Moves {
    let mut mv = Moves::default();
    let epd = cache.exalted_per_divine.max(0.0);

    // Preço por nome (não único), em exalted.
    let price_of = |name: &str| -> Option<f64> {
        cache.lookup(name).filter(|p| !is_unique_cat(&p.category)).map(|p| p.value * epd)
    };

    for fam in FAMILIES {
        // blocos da família, por tier
        let mut by_tier: HashMap<&str, usize> = HashMap::new();
        for (i, b) in f.blocks.iter().enumerate() {
            if b.ty == fam.ty
                && b.base_line.is_some()
                && (fam.tiers.iter().any(|t| t.0 == b.tier) || fam.source_only.contains(&b.tier.as_str()))
            {
                by_tier.insert(b.tier.as_str(), i);
            }
        }
        let active: Vec<(&'static str, usize)> =
            fam.tiers.iter().copied().filter(|t| by_tier.contains_key(t.0)).collect();
        if active.len() < 2 {
            continue;
        }
        // mesma linha Class em todos os blocos, senão a mudança de bloco alteraria a semântica
        let classes: HashSet<String> = by_tier
            .values()
            .map(|&i| f.blocks[i].class_line.map(|c| f.lines[c].trim().to_string()).unwrap_or_default())
            .collect();
        if classes.len() != 1 {
            mv.skipped_families += 1;
            continue;
        }
        let mut members: HashMap<&str, Vec<String>> = HashMap::new();
        let mut ok = true;
        for (&t, &bi) in &by_tier {
            match parse_names(&f.lines[f.blocks[bi].base_line.unwrap()]) {
                Some(v) => {
                    members.insert(t, v);
                }
                None => ok = false,
            }
        }
        if !ok {
            mv.skipped_families += 1;
            continue;
        }

        let mut new_sets: HashMap<&str, Vec<String>> = by_tier.keys().map(|&t| (t, vec![])).collect();
        let mut moved = 0usize;
        let mut ordered: Vec<(&str, usize)> = by_tier.iter().map(|(&t, &i)| (t, i)).collect();
        ordered.sort_by_key(|x| x.1);
        let mut seen: HashSet<String> = HashSet::new();
        for (orig, _) in ordered {
            let names = &members[orig];
            for n in names {
                if !seen.insert(n.to_lowercase()) {
                    continue; // repetido em bloco posterior (o primeiro vence no jogo)
                }
                let target = match price_of(n) {
                    Some(px) => pick_tier(px, &active, &opt.currency_bands_ex),
                    None if fam.source_only.contains(&orig) => orig,
                    None => orig,
                };
                // itens baratos de tiers de origem (exhide) só sobem se atingirem o mínimo
                let target = if fam.source_only.contains(&orig) && price_of(n).is_some_and(|p| p < opt.currency_bands_ex[4]) {
                    orig
                } else {
                    target
                };
                if target != orig {
                    moved += 1;
                    mv.log.push(format!("{n}: {orig} -> {target} ({:.1} ex)", price_of(n).unwrap_or(0.0)));
                }
                new_sets.get_mut(target).unwrap().push(n.clone());
            }
        }
        if moved == 0 {
            continue;
        }
        mv.currency_like += moved;
        let mut edits = vec![];
        for (&t, set) in &new_sets {
            let bi = by_tier[t];
            let new_sorted = sorted_names(set.clone());
            let mut old_sorted = members[t].clone();
            old_sorted.sort_by_key(|a| a.to_lowercase());
            old_sorted.dedup();
            if new_sorted != old_sorted {
                edits.push(Edit { block: bi, names: new_sorted });
            }
        }
        mv.blocks_rewritten += apply_edits(f, edits);
    }

    retier_uniques(f, cache, opt, &mut mv);
    mv
}

fn retier_uniques(f: &mut FilterFile, cache: &PriceCache, opt: &FilterOptions, mv: &mut Moves) {
    let epd = cache.exalted_per_divine.max(0.0);
    // maior preço (ex) de qualquer único por base
    let mut max_by_base: HashMap<String, f64> = HashMap::new();
    for p in cache.iter() {
        if !is_unique_cat(&p.category) || p.listings.unwrap_or(u32::MAX) < opt.unique_min_listings {
            continue;
        }
        if let Some(b) = &p.base {
            let e = max_by_base.entry(b.trim().to_lowercase()).or_insert(0.0);
            *e = e.max(p.value * epd);
        }
    }
    const TIERS: &[(&str, usize)] = &[("t1", 0), ("t2", 1), ("t3", 2), ("hideable", 3)];
    let bands: [f64; 5] =
        [opt.unique_bands_ex[0], opt.unique_bands_ex[1], opt.unique_bands_ex[2], 0.0, 0.0];

    let mut by_tier: HashMap<&str, usize> = HashMap::new();
    let mut known: HashSet<String> = HashSet::new();
    for (i, b) in f.blocks.iter().enumerate() {
        if b.ty != "uniques" || b.base_line.is_none() {
            continue;
        }
        if let Some(names) = parse_names(&f.lines[b.base_line.unwrap()]) {
            known.extend(names.iter().map(|n| n.to_lowercase()));
        }
        // só os blocos t1/t2/t3/hideable simples (sem condição de estado)
        if TIERS.iter().any(|t| t.0 == b.tier) {
            let simple = !f.lines[b.start..b.end].iter().any(|l| {
                matches!(first_word(l), "Sockets" | "Quality" | "Corrupted" | "TwiceCorrupted" | "HasVaalUniqueMod")
            });
            if simple {
                by_tier.insert(b.tier.as_str(), i);
            }
        }
    }
    let active: Vec<(&'static str, usize)> = TIERS.iter().copied().filter(|t| by_tier.contains_key(t.0)).collect();
    if active.len() < 2 {
        mv.skipped_families += 1;
        return;
    }
    let mut members: HashMap<&str, Vec<String>> = HashMap::new();
    for (&t, &bi) in &by_tier {
        match parse_names(&f.lines[f.blocks[bi].base_line.unwrap()]) {
            Some(v) => {
                members.insert(t, v);
            }
            None => {
                mv.skipped_families += 1;
                return;
            }
        }
    }
    let mut new_sets: HashMap<&str, Vec<String>> = by_tier.keys().map(|&t| (t, vec![])).collect();
    let mut moved = 0;
    let mut ordered: Vec<(&str, usize)> = by_tier.iter().map(|(&t, &i)| (t, i)).collect();
    ordered.sort_by_key(|x| x.1);
    let mut seen: HashSet<String> = HashSet::new();
    for (orig, _) in ordered {
        let names = &members[orig];
        for n in names {
            if !seen.insert(n.to_lowercase()) {
                continue;
            }
            let target = match max_by_base.get(&n.to_lowercase()) {
                Some(&px) => pick_tier(px, &active, &bands),
                None => orig,
            };
            if target != orig {
                moved += 1;
            }
            new_sets.get_mut(target).unwrap().push(n.clone());
        }
    }
    // bases com único valioso que nenhum bloco de únicos conhece
    let mut added = 0;
    let mut unknown: Vec<(&String, &f64)> = max_by_base.iter().filter(|(b, _)| !known.contains(*b)).collect();
    unknown.sort_by(|a, b| a.0.cmp(b.0));
    for (b, &px) in unknown {
        let t = pick_tier(px, &active, &bands);
        if t == "hideable" || t == "t3" {
            continue;
        }
        // nome com a capitalização do cache
        let nice = cache
            .iter()
            .find(|p| is_unique_cat(&p.category) && p.base.as_deref().is_some_and(|x| x.trim().to_lowercase() == *b))
            .and_then(|p| p.base.clone())
            .unwrap_or_else(|| b.clone());
        new_sets.get_mut(t).unwrap().push(nice);
        added += 1;
    }
    if moved == 0 && added == 0 {
        return;
    }
    mv.uniques += moved;
    mv.uniques_added += added;
    let mut edits = vec![];
    for (&t, set) in &new_sets {
        let bi = by_tier[t];
        let new_sorted = sorted_names(set.clone());
        let mut old_sorted = members[t].clone();
        old_sorted.sort_by_key(|a| a.to_lowercase());
        old_sorted.dedup();
        if new_sorted != old_sorted {
            edits.push(Edit { block: bi, names: new_sorted });
        }
    }
    mv.blocks_rewritten += apply_edits(f, edits);
}

// ---------------------------------------------------------------- destaques

#[derive(Debug, Clone, Default, Serialize)]
pub struct Highlights {
    pub build_bases: usize,
    pub build_uniques: usize,
    pub high_value_items: usize,
}

fn quote_list(names: &[String]) -> String {
    names.iter().map(|n| format!("\"{}\"", n.replace('"', ""))).collect::<Vec<_>>().join(" ")
}

/// Insere os blocos de destaque antes do primeiro bloco do NeverSink.
pub fn add_highlights(f: &mut FilterFile, cache: &PriceCache, opt: &FilterOptions) -> Highlights {
    let mut h = Highlights::default();
    let nl = f.ending();
    let mut out: Vec<String> = vec![];
    let ilvl = opt.build_min_ilvl.map(|n| format!("\tItemLevel >= {n}{nl}")).unwrap_or_default();

    // 1) bases da build
    let bases = sorted_names(opt.build_bases.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect());
    if !bases.is_empty() {
        h.build_bases = bases.len();
        out.push(format!("Show # $type->exilecodex $tier->buildbases{nl}"));
        out.push(format!("\tBaseType == {}{nl}", quote_list(&bases)));
        out.push(ilvl.clone());
        out.push(format!(
            "\tSetFontSize 45{nl}\tSetTextColor 0 0 0 255{nl}\tSetBorderColor 0 255 255 255{nl}\tSetBackgroundColor 0 200 255 255{nl}\tPlayAlertSound 2 300{nl}\tPlayEffect Cyan{nl}\tMinimapIcon 0 Cyan Diamond{nl}{nl}"
        ));
    }
    // 2) únicos da build: o nome e as bases onde existem no cache
    let uniq: Vec<String> = opt.build_uniques.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if !uniq.is_empty() {
        let mut names: Vec<String> = uniq.clone();
        for u in &uniq {
            for p in cache.iter().filter(|p| is_unique_cat(&p.category) && p.name.eq_ignore_ascii_case(u)) {
                if let Some(b) = &p.base {
                    names.push(b.clone());
                }
            }
        }
        let names = sorted_names(names);
        h.build_uniques = uniq.len();
        out.push(format!("Show # $type->exilecodex $tier->builduniques{nl}"));
        out.push(format!("\tRarity Unique{nl}"));
        out.push(format!("\tBaseType == {}{nl}", quote_list(&names)));
        out.push(format!(
            "\tSetFontSize 45{nl}\tSetTextColor 255 255 255 255{nl}\tSetBorderColor 0 255 255 255{nl}\tSetBackgroundColor 0 120 200 255{nl}\tPlayAlertSound 6 300{nl}\tPlayEffect Cyan{nl}\tMinimapIcon 0 Cyan Star{nl}{nl}"
        ));
    }
    // 3) itens caros (qualquer categoria menos únicos)
    if opt.min_exalted_show > 0.0 {
        let epd = cache.exalted_per_divine;
        let mut v: Vec<String> = cache
            .iter()
            .filter(|p| !is_unique_cat(&p.category) && p.value * epd >= opt.min_exalted_show && !p.name.contains('('))
            .map(|p| p.name.clone())
            .collect();
        v = sorted_names(v);
        if !v.is_empty() {
            h.high_value_items = v.len();
            out.push(format!("Show # $type->exilecodex $tier->highvalue{nl}"));
            out.push(format!("\tBaseType == {}{nl}", quote_list(&v)));
            out.push(format!(
                "\tSetFontSize 45{nl}\tSetTextColor 255 0 0 255{nl}\tSetBorderColor 255 0 0 255{nl}\tSetBackgroundColor 255 255 255 255{nl}\tPlayAlertSound 6 300{nl}\tPlayEffect Red{nl}\tMinimapIcon 0 Red Star{nl}{nl}"
            ));
        }
    }
    if out.is_empty() {
        return h;
    }
    out.retain(|l| !l.is_empty());
    let at = f.blocks.first().map(|b| b.start).unwrap_or(f.lines.len());
    let banner = format!(
        "#------------------------------------{nl}# ExileCodex: destaques da build e de preço alto (inseridos antes do filtro base){nl}#------------------------------------{nl}"
    );
    let mut ins = vec![banner];
    ins.extend(out);
    let n = ins.len();
    f.lines.splice(at..at, ins);
    // reindexa blocos
    let (first_new_end, _) = (at + n, ());
    for b in &mut f.blocks {
        b.start += n;
        b.end += n;
        b.class_line = b.class_line.map(|x| x + n);
        b.base_line = b.base_line.map(|x| x + n);
    }
    let _ = first_new_end;
    // blocos novos entram na lista
    let reparsed = FilterFile::parse(&f.to_text());
    f.blocks = reparsed.blocks;
    h
}

// ---------------------------------------------------------------- download / cache

pub fn neversink_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(p) => PathBuf::from(p).join("ExileCodex").join("cache").join("neversink"),
        None => PathBuf::from("cache").join("neversink"),
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).user_agent(USER_AGENT).build().into()
}

fn pct(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            ' ' => o.push_str("%20"),
            '\'' => o.push_str("%27"),
            '(' => o.push_str("%28"),
            ')' => o.push_str("%29"),
            c => o.push(c),
        }
    }
    o
}

/// Nome do arquivo no repositório (caminho relativo).
pub fn repo_path(strictness: u8, style: Option<&str>) -> Result<String> {
    let s = STRICT_NAMES.get(strictness as usize).context("strictness deve ser 0..6")?;
    Ok(match style {
        None => format!("NeverSink's filter 2 - {s}.filter"),
        Some(st) => {
            let up = st.to_uppercase();
            format!("(STYLE) {up}/NeverSink's filter 2 - {s} ({}) .filter", st.to_lowercase())
        }
    })
}

/// Última tag de release do repositório.
pub fn latest_tag() -> Result<String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let api = (|| -> Result<String> {
        let v: serde_json::Value =
            agent().get(&url).header("Accept", "application/vnd.github+json").call()?.body_mut().read_json()?;
        v["tag_name"].as_str().map(str::to_string).context("release sem tag_name")
    })();
    if let Ok(t) = api {
        return Ok(t);
    }
    // API sem limite de uso restante (60/h sem token): lê o cabeçalho do filtro na main.
    let raw = format!("https://raw.githubusercontent.com/{REPO}/main/{}", pct(&repo_path(DEFAULT_STRICTNESS, None)?));
    let head = agent().get(&raw).call()?.body_mut().read_to_string()?;
    FilterFile::parse(&head).version().context("cabeçalho sem VERSION")
}

fn cache_file(tag: &str, strictness: u8, style: Option<&str>) -> PathBuf {
    let name = match style {
        Some(s) => format!("s{strictness}-{}.filter", s.to_lowercase()),
        None => format!("s{strictness}.filter"),
    };
    neversink_dir().join(tag).join(name)
}

fn current_tag_file() -> PathBuf {
    neversink_dir().join("current.txt")
}

/// Tag instalada localmente (se houver).
pub fn current_tag() -> Option<String> {
    std::fs::read_to_string(current_tag_file()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Baixa (se preciso) o arquivo da tag e devolve o caminho local.
pub fn download(tag: &str, strictness: u8, style: Option<&str>) -> Result<PathBuf> {
    let dest = cache_file(tag, strictness, style);
    if dest.exists() {
        return Ok(dest);
    }
    let rel = repo_path(strictness, style)?;
    // pct() não toca em '/', que separa a pasta do estilo
    let url = format!("https://raw.githubusercontent.com/{REPO}/{tag}/{}", pct(&rel));
    let body = agent().get(&url).call().with_context(|| format!("baixando {url}"))?.body_mut().read_to_string()?;
    if !body.contains("$type->") {
        bail!("arquivo baixado não parece um filtro do NeverSink: {url}");
    }
    std::fs::create_dir_all(dest.parent().unwrap())?;
    let tmp = dest.with_extension("tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateReport {
    pub previous: Option<String>,
    pub latest: String,
    pub updated: bool,
    pub path: String,
}

/// Verifica a última release e baixa se for nova (ou se o arquivo não existir).
pub fn update(strictness: u8, style: Option<&str>) -> Result<UpdateReport> {
    let latest = latest_tag()?;
    let previous = current_tag();
    let had = cache_file(&latest, strictness, style).exists();
    let path = download(&latest, strictness, style)?;
    std::fs::create_dir_all(neversink_dir())?;
    std::fs::write(current_tag_file(), &latest)?;
    Ok(UpdateReport { previous: previous.clone(), updated: !had || previous.as_deref() != Some(&latest), latest, path: path.display().to_string() })
}

/// Pasta de filtros do PoE2 do usuário.
pub fn default_output_path() -> PathBuf {
    let base = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
    base.join("Documents").join("My Games").join("Path of Exile 2").join("ExileCodex.filter")
}

// ---------------------------------------------------------------- geração

#[derive(Debug, Clone, Serialize)]
pub struct GenReport {
    pub version: String,
    pub strictness: u8,
    pub style: Option<String>,
    pub moves: Moves,
    pub highlights: Highlights,
    pub show_blocks: usize,
    pub hide_blocks: usize,
    pub bytes: usize,
    pub elapsed_ms: u128,
    pub output: String,
    pub note: &'static str,
}

pub const NOTE: &str = "filtros não afetam vendedores/lojas";

/// Núcleo puro: texto do NeverSink + cache → texto novo.
pub fn generate_text(src: &str, cache: &PriceCache, opt: &FilterOptions) -> (String, Moves, Highlights, FilterFile) {
    let mut f = FilterFile::parse(src);
    let moves = retier(&mut f, cache, opt);
    let hl = add_highlights(&mut f, cache, opt);
    // aviso no cabeçalho (comentário; não muda a sintaxe)
    let nl = f.ending();
    let banner = format!(
        "# GERADO PELO EXILECODEX sobre o filtro do NeverSink (veja a licença do original). Tiers reescritos pelos preços do poe.ninja.{nl}# NOTA: filtros nao afetam vendedores/lojas.{nl}"
    );
    f.lines.insert(0, banner);
    for b in &mut f.blocks {
        b.start += 1;
        b.end += 1;
        b.class_line = b.class_line.map(|x| x + 1);
        b.base_line = b.base_line.map(|x| x + 1);
    }
    let text = f.to_text();
    (text, moves, hl, f)
}

/// Gera o filtro completo e grava em `out`.
pub fn generate(
    strictness: u8,
    style: Option<&str>,
    cache: &PriceCache,
    opt: &FilterOptions,
    out: &Path,
) -> Result<GenReport> {
    let t0 = std::time::Instant::now();
    let tag = match current_tag() {
        Some(t) if cache_file(&t, strictness, style).exists() => t,
        _ => update(strictness, style)?.latest,
    };
    let path = cache_file(&tag, strictness, style);
    let src = std::fs::read_to_string(&path).with_context(|| format!("lendo {}", path.display()))?;
    let (text, moves, highlights, f) = generate_text(&src, cache, opt);
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(out, &text).with_context(|| format!("gravando {}", out.display()))?;
    Ok(GenReport {
        version: f.version().unwrap_or(tag),
        strictness,
        style: style.map(str::to_string),
        moves,
        highlights,
        show_blocks: f.show_count(),
        hide_blocks: f.hide_count(),
        bytes: text.len(),
        elapsed_ms: t0.elapsed().as_millis(),
        output: out.display().to_string(),
        note: NOTE,
    })
}

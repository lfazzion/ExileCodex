//! Parser do texto que o jogo copia com Ctrl+C (e Ctrl+Alt+C, formato avancado)
//! sobre um item. Zero-copia: `Item` empresta do texto de entrada; a unica
//! alocacao e o `Vec` de mods. O overlay chama isto a cada consulta.
//!
//! A deteccao e baseada em rotulos (`Labels`), para permitir localizacao no futuro.

use anyhow::{bail, Result};

/// Raridade como impressa na linha `Rarity:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rarity {
    Normal,
    Magic,
    Rare,
    Unique,
    Currency,
    Gem,
    /// Qualquer outro valor (ex.: quest items).
    Other,
}

/// Origem/tipo de uma linha de mod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModKind {
    Implicit,
    Explicit,
    Rune,
    Enchant,
    Crafted,
    Desecrated,
    Fractured,
    /// Modificador unico (formato avancado).
    Unique,
}

/// Prefixo/sufixo (so no formato avancado).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Affix {
    Prefix,
    Suffix,
}

/// Uma linha de mod. `tier`, `name`, `tags` e `affix` so existem no formato avancado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mod<'a> {
    pub text: &'a str,
    pub kind: ModKind,
    pub affix: Option<Affix>,
    pub tier: Option<u8>,
    pub name: Option<&'a str>,
    pub tags: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Requirements {
    pub level: u16,
    pub str_: u16,
    pub dex: u16,
    pub int: u16,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    pub corrupted: bool,
    pub unidentified: bool,
    pub mirrored: bool,
    pub sanctified: bool,
}

/// Idioma do cliente que gerou o texto; nomes em `PtBr` precisam de traducao.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    PtBr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item<'a> {
    pub lang: Lang,
    pub item_class: &'a str,
    pub rarity: Rarity,
    pub name: Option<&'a str>,
    pub base_type: &'a str,
    pub item_level: Option<u16>,
    pub quality: Option<u8>,
    /// (atual, maximo)
    pub stack_size: Option<(u32, u32)>,
    pub gem_level: Option<u8>,
    pub map_tier: Option<u8>,
    /// Texto bruto da linha `Sockets:` (ex.: "S S S").
    pub sockets: Option<&'a str>,
    pub socket_count: u8,
    pub requirements: Requirements,
    pub flags: Flags,
    pub mods: Vec<Mod<'a>>,
}

/// Rotulos dependentes de idioma. Hoje so ingles.
pub struct Labels {
    pub lang: Lang,
    pub rar_normal: &'static str,
    pub rar_magic: &'static str,
    pub rar_rare: &'static str,
    pub rar_unique: &'static str,
    pub rar_currency: &'static str,
    pub rar_gem: &'static str,
    /// Palavra do tier no cabecalho avancado ("Tier" / "Nível").
    pub adv_tier: &'static str,
    pub adv_implicit: &'static str,
    pub adv_prefix: &'static str,
    pub adv_suffix: &'static str,
    pub adv_unique: &'static str,
    pub adv_desecrated: &'static str,
    pub adv_fractured: &'static str,
    pub adv_crafted: &'static str,
    pub adv_rune: &'static str,
    pub adv_enchant: &'static str,
    pub item_class: &'static str,
    pub rarity: &'static str,
    pub item_level: &'static str,
    pub quality: &'static str,
    pub stack_size: &'static str,
    pub level: &'static str,
    pub tier: &'static str,
    pub map_tier: &'static str,
    pub sockets: &'static str,
    pub requires: &'static str,
    pub requirements: &'static str,
    pub strength: &'static str,
    pub dexterity: &'static str,
    pub intelligence: &'static str,
    pub corrupted: &'static str,
    pub twice_corrupted: &'static str,
    pub mirrored: &'static str,
    pub unidentified: &'static str,
    pub sanctified: &'static str,
}

pub const EN: Labels = Labels {
    lang: Lang::En,
    rar_normal: "Normal",
    rar_magic: "Magic",
    rar_rare: "Rare",
    rar_unique: "Unique",
    rar_currency: "Currency",
    rar_gem: "Gem",
    adv_tier: "Tier",
    adv_implicit: "Implicit",
    adv_prefix: "Prefix",
    adv_suffix: "Suffix",
    adv_unique: "Unique",
    adv_desecrated: "Desecrated",
    adv_fractured: "Fractured",
    adv_crafted: "Crafted",
    adv_rune: "Rune",
    adv_enchant: "Enchant",
    item_class: "Item Class",
    rarity: "Rarity",
    item_level: "Item Level",
    quality: "Quality",
    stack_size: "Stack Size",
    level: "Level",
    tier: "Waystone Tier",
    map_tier: "Map Tier",
    sockets: "Sockets",
    requires: "Requires",
    requirements: "Requirements:",
    strength: "Str",
    dexterity: "Dex",
    intelligence: "Int",
    corrupted: "Corrupted",
    twice_corrupted: "Twice Corrupted",
    mirrored: "Mirrored",
    unidentified: "Unidentified",
    sanctified: "Sanctified",
};

/// Portugues do Brasil. Confirmados por capturas reais: Classe do Item, Raridade
/// (Raro, Único, Moeda, Gema, Mágico), Nível do Item, Tamanho da Pilha, Qualidade,
/// Requer/Nível/Des/Int, Encaixes, cabecalhos avancados (Implícito/Prefixo/Sufixo/Único, Nível).
/// Inferidos (sem captura): Normal, "For", Corrompido, Espelhado, Não Identificado,
/// Santificado, Requisitos, tiers de waystone e palavras desecrated/fractured/crafted/rune/enchant.
pub const PT_BR: Labels = Labels {
    lang: Lang::PtBr,
    rar_normal: "Normal",
    rar_magic: "Mágico",
    rar_rare: "Raro",
    rar_unique: "Único",
    rar_currency: "Moeda",
    rar_gem: "Gema",
    adv_tier: "Nível",
    adv_implicit: "Implícito",
    adv_prefix: "Prefixo",
    adv_suffix: "Sufixo",
    adv_unique: "Único",
    adv_desecrated: "Profanado",
    adv_fractured: "Fraturado",
    adv_crafted: "Criado",
    adv_rune: "Runa",
    adv_enchant: "Encantamento",
    item_class: "Classe do Item",
    rarity: "Raridade",
    item_level: "Nível do Item",
    quality: "Qualidade",
    stack_size: "Tamanho da Pilha",
    level: "Nível",
    tier: "Nível da Pedra do Caminho",
    map_tier: "Tier do Mapa",
    sockets: "Encaixes",
    requires: "Requer",
    requirements: "Requisitos:",
    strength: "For",
    dexterity: "Des",
    intelligence: "Int",
    corrupted: "Corrompido",
    twice_corrupted: "Corrompido Duas Vezes",
    mirrored: "Espelhado",
    unidentified: "Não Identificado",
    sanctified: "Santificado",
};

const SEP: &str = "--------";

/// Parseia o texto copiado do jogo; detecta ingles ou pt-BR pela primeira linha.
pub fn parse(text: &str) -> Result<Item<'_>> {
    let t = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    let l = if t.starts_with(PT_BR.item_class) || t.starts_with(PT_BR.rarity) {
        &PT_BR
    } else {
        &EN
    };
    parse_with(text, l)
}

#[inline]
fn clean(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{3164}' || c == '\u{FEFF}')
}

pub fn parse_with<'a>(text: &'a str, l: &Labels) -> Result<Item<'a>> {
    let mut lines = text.lines().map(clean);

    // Cabecalho: ate o primeiro separador.
    let mut item_class = "";
    let mut rarity_s: Option<&str> = None;
    let mut names: [&str; 2] = [""; 2];
    let mut n_names = 0usize;
    for line in lines.by_ref() {
        if line == SEP {
            if rarity_s.is_some() {
                break;
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if let Some(v) = label(line, l.item_class) {
            item_class = v;
        } else if let Some(v) = label(line, l.rarity) {
            rarity_s = Some(v);
        } else if rarity_s.is_some() && n_names < 2 {
            names[n_names] = line;
            n_names += 1;
        }
    }
    let Some(rarity_s) = rarity_s else {
        bail!("linha 'Rarity:' ausente: nao parece um item copiado do jogo");
    };
    let rarity = if rarity_s == l.rar_normal {
        Rarity::Normal
    } else if rarity_s == l.rar_magic {
        Rarity::Magic
    } else if rarity_s == l.rar_rare {
        Rarity::Rare
    } else if rarity_s == l.rar_unique {
        Rarity::Unique
    } else if rarity_s == l.rar_currency {
        Rarity::Currency
    } else if rarity_s == l.rar_gem {
        Rarity::Gem
    } else {
        Rarity::Other
    };
    let (name, base_type) = match n_names {
        0 => bail!("item sem nome/base"),
        1 => (None, names[0]),
        _ => (Some(names[0]), names[1]),
    };

    let mut it = Item {
        lang: l.lang,
        item_class,
        rarity,
        name,
        base_type,
        item_level: None,
        quality: None,
        stack_size: None,
        gem_level: None,
        map_tier: None,
        sockets: None,
        socket_count: 0,
        requirements: Requirements::default(),
        flags: Flags::default(),
        mods: Vec::with_capacity(8),
    };
    let gear = matches!(
        rarity,
        Rarity::Normal | Rarity::Magic | Rarity::Rare | Rarity::Unique
    );

    // Formato avancado: ha cabecalhos `{ ... }`; ai so as linhas sob um cabecalho sao mods.
    let advanced = text.starts_with("{ ") || text.contains("\n{ ");
    let mut in_req = false;
    let mut adv: Option<Adv<'a>> = None;
    for line in lines {
        if line == SEP {
            in_req = false;
            adv = None;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if line.starts_with("{ ") && line.ends_with('}') {
            adv = Some(parse_adv(&line[2..line.len() - 1], l));
            continue;
        }
        // Linhas-bandeira.
        if line == l.corrupted || line == l.twice_corrupted {
            it.flags.corrupted = true;
            continue;
        }
        if line == l.mirrored {
            it.flags.mirrored = true;
            continue;
        }
        if line == l.unidentified {
            it.flags.unidentified = true;
            continue;
        }
        if line == l.sanctified {
            it.flags.sanctified = true;
            continue;
        }
        if line == l.requirements {
            in_req = true;
            continue;
        }
        // Mod com marcador explicito no fim.
        if let Some((text, kind)) = split_tag(line) {
            push_mod(&mut it.mods, text, Some(kind), adv.as_ref());
            continue;
        }
        if adv.is_some() && !line.starts_with('(') {
            push_mod(&mut it.mods, line, None, adv.as_ref());
            continue;
        }
        if in_req {
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim();
                let n = num(v).unwrap_or(0) as u16;
                if k == l.level {
                    it.requirements.level = n;
                    continue;
                } else if k == l.strength {
                    it.requirements.str_ = n;
                    continue;
                } else if k == l.dexterity {
                    it.requirements.dex = n;
                    continue;
                } else if k == l.intelligence {
                    it.requirements.int = n;
                    continue;
                }
            }
        }
        if let Some((k, v)) = line.split_once(": ") {
            if k == l.item_level {
                it.item_level = num(v).map(|n| n as u16);
            } else if k == l.quality {
                it.quality = num(v).map(|n| n.min(255) as u8);
            } else if k == l.stack_size {
                if let Some((a, b)) = v.split_once('/') {
                    if let (Some(a), Some(b)) = (num(a), num(b)) {
                        it.stack_size = Some((a, b));
                    }
                }
            } else if k == l.level {
                it.gem_level = num(v).map(|n| n.min(255) as u8);
            } else if k == l.tier || k == l.map_tier {
                it.map_tier = num(v).map(|n| n.min(255) as u8);
            } else if k == l.sockets {
                it.sockets = Some(v);
                it.socket_count = v
                    .split_ascii_whitespace()
                    .filter(|t| t.bytes().all(|b| b.is_ascii_alphabetic()))
                    .count() as u8;
            } else if k == l.requires {
                parse_requires(v, l, &mut it.requirements);
            }
            // Chave desconhecida (Armour:, Spirit:, ...): ignorada.
            continue;
        }
        if line.starts_with('(') {
            continue; // texto de lembrete
        }
        if !advanced && gear && line.bytes().any(|b| b.is_ascii_digit()) {
            push_mod(&mut it.mods, line, None, adv.as_ref());
        }
    }
    Ok(it)
}

impl<'a> Item<'a> {
    /// Chave usada pelo cache de precos: unico -> nome; demais -> base.
    pub fn price_name(&self) -> &str {
        match (self.rarity, self.name) {
            (Rarity::Unique, Some(n)) => n,
            _ => self.base_type,
        }
    }

    pub fn mods_of(&self, kind: ModKind) -> impl Iterator<Item = &Mod<'a>> {
        self.mods.iter().filter(move |m| m.kind == kind)
    }
}

struct Adv<'a> {
    kind: ModKind,
    affix: Option<Affix>,
    tier: Option<u8>,
    name: Option<&'a str>,
    tags: Option<&'a str>,
}

/// `Prefix Modifier "Stalwart" (Tier: 3) — Life, Defences`
fn parse_adv<'a>(inner: &'a str, l: &Labels) -> Adv<'a> {
    let inner = inner.trim();
    let (head, tags) = match inner.split_once(" \u{2014} ").or_else(|| inner.split_once(" - ")) {
        Some((h, t)) => (h, Some(t.trim())),
        None => (inner, None),
    };
    let kind = if head.contains(l.adv_implicit) {
        ModKind::Implicit
    } else if head.contains(l.adv_desecrated) {
        ModKind::Desecrated
    } else if head.contains(l.adv_fractured) {
        ModKind::Fractured
    } else if head.contains(l.adv_crafted) || head.contains("Master") {
        ModKind::Crafted
    } else if head.contains(l.adv_rune) {
        ModKind::Rune
    } else if head.contains(l.adv_enchant) {
        ModKind::Enchant
    } else if head.contains(l.adv_unique) {
        ModKind::Unique
    } else {
        ModKind::Explicit
    };
    let affix = if head.contains(l.adv_prefix) {
        Some(Affix::Prefix)
    } else if head.contains(l.adv_suffix) {
        Some(Affix::Suffix)
    } else {
        None
    };
    let name = head.split_once('"').and_then(|(_, r)| r.split_once('"')).map(|(n, _)| n);
    let tier = head.split_once('(').and_then(|(_, r)| {
        let r = r.strip_prefix(l.adv_tier)?.strip_prefix(": ")?;
        num(r).map(|n| n.min(255) as u8)
    });
    Adv { kind, affix, tier, name, tags }
}

fn push_mod<'a>(v: &mut Vec<Mod<'a>>, text: &'a str, tag: Option<ModKind>, adv: Option<&Adv<'a>>) {
    let kind = tag.or(adv.map(|a| a.kind)).unwrap_or(ModKind::Explicit);
    v.push(Mod {
        text,
        kind,
        affix: adv.and_then(|a| a.affix),
        tier: adv.and_then(|a| a.tier),
        name: adv.and_then(|a| a.name),
        tags: adv.and_then(|a| a.tags),
    });
}

fn split_tag(line: &str) -> Option<(&str, ModKind)> {
    if !line.ends_with(')') {
        return None;
    }
    const TAGS: [(&str, ModKind); 6] = [
        (" (implicit)", ModKind::Implicit),
        (" (rune)", ModKind::Rune),
        (" (enchant)", ModKind::Enchant),
        (" (crafted)", ModKind::Crafted),
        (" (desecrated)", ModKind::Desecrated),
        (" (fractured)", ModKind::Fractured),
    ];
    for (t, k) in TAGS {
        if let Some(s) = line.strip_suffix(t) {
            return Some((s, k));
        }
    }
    None
}

/// `Rotulo: valor` -> valor.
fn label<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.strip_prefix(name)?.strip_prefix(':').map(str::trim)
}

/// Primeiro numero inteiro (aceita virgulas de milhar) da string.
fn num(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && !b[i].is_ascii_digit() {
        i += 1;
    }
    if i == b.len() {
        return None;
    }
    let mut n: u32 = 0;
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b',') {
        if b[i] != b',' {
            n = n.saturating_mul(10).saturating_add((b[i] - b'0') as u32);
        }
        i += 1;
    }
    Some(n)
}

/// `Level 28, 20 Str, 10 Dex`
fn parse_requires(v: &str, l: &Labels, r: &mut Requirements) {
    for part in v.split(',') {
        let part = part.trim();
        let Some(n) = num(part) else { continue };
        let n = n as u16;
        if part.starts_with(l.level) {
            r.level = n;
        } else if part.ends_with(l.strength) {
            r.str_ = n;
        } else if part.ends_with(l.dexterity) {
            r.dex = n;
        } else if part.ends_with(l.intelligence) {
            r.int = n;
        }
    }
}

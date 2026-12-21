//! Triagem local de raros e mágicos, sem rede: olha os tiers do formato avançado (Ctrl+Alt+C)
//! e decide se vale gastar uma consulta de trade.
//!
//! Direção do tier (conferida no código do Exiled Exchange 2 e no poe2db): o número do
//! `(Tier: N)` em inglês, e `(Nível: N)` em pt-BR, é o **tier do afixo** e **1 é o melhor**;
//! números maiores são piores. Exemplo: "Serrilhado" (50-64% de dano físico, nível de afixo 8)
//! aparece como `Nível: 7` porque só existem 8 tiers (Merciless = 1 ... Heavy = 8).
//! O `Nível` do cabeçalho do afixo NÃO é o nível do item nem o nível mínimo do afixo.
//!
//! Regras (simples e transparentes):
//! - só contam mods explícitos (prefixo/sufixo, profanado, fraturado, criado); implícitos e runas não;
//! - um mod é "valioso" se pertence a um grupo da lista abaixo (e a classe do item aceita o grupo);
//! - **Promissor**: 2 ou mais mods valiosos de tier <= 2, ou 1 deles e mais 2 valiosos de tier <= 4;
//! - **Lixo**: nenhum mod valioso de tier <= 4 e no máximo 1 mod qualquer de tier <= 2;
//! - **Talvez**: o resto, e tudo que a triagem não cobre (sem tiers, único, flasco, joia...).

use crate::item::{Item, ModKind, Rarity};
use crate::trade::category_for;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Lixo,
    Talvez,
    Promissor,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Lixo => "LIXO",
            Verdict::Talvez => "talvez",
            Verdict::Promissor => "promissor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Triage {
    pub verdict: Verdict,
    pub reason: String,
}

/// Tier <= isto conta como topo.
pub const TOP_TIER: u8 = 2;
/// Tier <= isto conta como bom.
pub const GOOD_TIER: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Weapon,
    Boots,
    Armour,
    Jewellery,
    Other,
}

fn kind_of(item_class: &str) -> Kind {
    match category_for(item_class) {
        Some(c) if c.starts_with("weapon.") => Kind::Weapon,
        Some("armour.boots") => Kind::Boots,
        Some(c) if c.starts_with("armour.") => Kind::Armour,
        Some(c) if c.starts_with("accessory.") => Kind::Jewellery,
        _ => Kind::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Life,
    EnergyShield,
    Resistance,
    MoveSpeed,
    SkillLevel,
    Crit,
    WeaponDamage,
    Spirit,
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Group::Life => "Vida",
            Group::EnergyShield => "Escudo de Energia",
            Group::Resistance => "Resistência",
            Group::MoveSpeed => "Vel. de movimento",
            Group::SkillLevel => "Nível de gemas",
            Group::Crit => "Crítico",
            Group::WeaponDamage => "Dano de arma",
            Group::Spirit => "Espírito",
        }
    }
}

/// Grupo valioso do mod (texto em inglês ou pt-BR), respeitando a classe do item.
fn group_of(text: &str, kind: Kind) -> Option<Group> {
    let t = text.to_lowercase();
    let has = |ws: &[&str]| ws.iter().any(|w| t.contains(w));
    let weapon = kind == Kind::Weapon;
    let g = if has(&["maximum life", "vida máxima"]) {
        Group::Life
    } else if has(&["spirit", "espírito"]) {
        Group::Spirit
    } else if has(&["to level of", "level of all", "ao nível d", "nível de todas"]) {
        Group::SkillLevel
    } else if has(&["movement speed", "velocidade de movimento"]) {
        Group::MoveSpeed
    } else if has(&["energy shield", "escudo de energia"]) && !has(&["recharge", "recarga"]) {
        Group::EnergyShield
    } else if has(&["resistance", "resistência", "resistencia"]) {
        Group::Resistance
    } else if has(&["critical", "crític"]) {
        Group::Crit
    } else if has(&[
        "physical damage",
        "elemental damage",
        "spell damage",
        "attack speed",
        "cast speed",
        "dano físico",
        "dano elemental",
        "dano de feitiço",
        "velocidade de ataque",
        "velocidade de conjuração",
        "velocidade de lançamento",
        "adds ",
        "adiciona ",
    ]) {
        Group::WeaponDamage
    } else {
        return None;
    };
    let ok = match g {
        Group::MoveSpeed => kind == Kind::Boots,
        Group::WeaponDamage => weapon,
        // Resistência e escudo de energia quase não têm valor em armas.
        Group::Resistance | Group::EnergyShield => !weapon,
        _ => true,
    };
    ok.then_some(g)
}

fn counts(m: &crate::item::Mod) -> bool {
    matches!(m.kind, ModKind::Explicit | ModKind::Desecrated | ModKind::Fractured | ModKind::Crafted)
}

pub fn triage(item: &Item) -> Triage {
    let t = |verdict, reason: &str| Triage { verdict, reason: reason.to_string() };
    if !matches!(item.rarity, Rarity::Magic | Rarity::Rare) {
        return t(Verdict::Talvez, "triagem só cobre mágicos e raros");
    }
    let kind = kind_of(item.item_class);
    if kind == Kind::Other {
        return t(Verdict::Talvez, "classe fora da triagem");
    }
    if item.flags.unidentified {
        return t(Verdict::Talvez, "item não identificado");
    }
    let mods: Vec<_> = item.mods.iter().filter(|m| counts(m)).collect();
    if mods.iter().all(|m| m.tier.is_none()) {
        return t(Verdict::Talvez, "sem tiers (precisa do Ctrl+Alt+C)");
    }

    let mut top_valuable: Vec<String> = Vec::new();
    let mut good_valuable: Vec<String> = Vec::new();
    let mut top_any = 0usize;
    let mut best: Option<(u8, Option<Group>)> = None;
    for m in &mods {
        let Some(tier) = m.tier else { continue };
        let g = group_of(m.text, kind);
        if best.is_none_or(|(b, _)| tier < b) {
            best = Some((tier, g));
        }
        if tier <= TOP_TIER {
            top_any += 1;
        }
        if let Some(g) = g {
            let label = format!("{} T{}", g.name(), tier);
            if tier <= TOP_TIER {
                top_valuable.push(label.clone());
            }
            if tier <= GOOD_TIER {
                good_valuable.push(label);
            }
        }
    }

    if top_valuable.len() >= 2 || (top_valuable.len() == 1 && good_valuable.len() >= 3) {
        return Triage { verdict: Verdict::Promissor, reason: good_valuable.join(", ") };
    }
    if good_valuable.is_empty() && top_any < 2 {
        let why = match best {
            Some((b, Some(g))) => format!("nenhum mod valioso bom; melhor: {} T{b}", g.name()),
            Some((b, None)) => format!("nenhum mod valioso; melhor tier T{b}"),
            None => "sem mods".to_string(),
        };
        return Triage { verdict: Verdict::Lixo, reason: why };
    }
    if good_valuable.is_empty() {
        return t(Verdict::Talvez, "só mods comuns de tier alto");
    }
    Triage { verdict: Verdict::Talvez, reason: good_valuable.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::parse;

    fn fixture(name: &str) -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/items").join(name);
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    fn tri(name: &str) -> Triage {
        let t = fixture(name);
        triage(&parse(&t).unwrap())
    }

    #[test]
    fn real_dagger_is_junk() {
        // Tiers 5/7/9/5 num item de nível 23: nenhum mod de tier baixo.
        let r = tri("real_ptbr_rare_dagger.txt");
        assert_eq!(r.verdict, Verdict::Lixo, "{r:?}");
        assert!(r.reason.contains("T5"), "{r:?}");
    }

    #[test]
    fn good_body_armour_is_promising() {
        let r = tri("rare_advanced.txt");
        assert_eq!(r.verdict, Verdict::Promissor, "{r:?}");
        assert!(r.reason.contains("Vida T1"), "{r:?}");
    }

    #[test]
    fn simple_format_and_others_are_maybe() {
        assert_eq!(tri("rare_simple.txt").verdict, Verdict::Talvez);
        assert_eq!(tri("unique.txt").verdict, Verdict::Talvez);
        assert_eq!(tri("currency.txt").verdict, Verdict::Talvez);
    }

    #[test]
    fn groups_respect_class() {
        assert_eq!(group_of("+30% to Movement Speed", Kind::Boots), Some(Group::MoveSpeed));
        assert_eq!(group_of("+30% to Movement Speed", Kind::Armour), None);
        assert_eq!(group_of("Aumenta a velocidade de movimento em 30%", Kind::Boots), Some(Group::MoveSpeed));
        assert_eq!(group_of("+31% to Fire Resistance", Kind::Weapon), None);
        assert_eq!(group_of("+31% to Fire Resistance", Kind::Armour), Some(Group::Resistance));
        assert_eq!(group_of("Dano físico aumentado em 52(50-64)%", Kind::Weapon), Some(Group::WeaponDamage));
        assert_eq!(group_of("Dano físico aumentado em 52%", Kind::Armour), None);
        assert_eq!(group_of("+3 to Level of all Spell Skills", Kind::Weapon), Some(Group::SkillLevel));
        assert_eq!(group_of("+80(70-89) to maximum Life", Kind::Armour), Some(Group::Life));
        assert_eq!(group_of("Causa acúmulo de atordoamento aumentado em 37%", Kind::Weapon), None);
    }

    #[test]
    fn thresholds() {
        let mk = |tiers: &[(&str, u8)]| {
            let mut s = String::from("Item Class: Helmets\nRarity: Rare\nDoom Crown\nHelm\n--------\nItem Level: 80\n--------\n");
            for (txt, t) in tiers {
                s.push_str(&format!("{{ Prefix Modifier \"X\" (Tier: {t}) — Life }}\n{txt}\n"));
            }
            s
        };
        let one_life_t1 = mk(&[("+90(80-99) to maximum Life", 1), ("+5(1-9) to Strength", 6)]);
        assert_eq!(triage(&parse(&one_life_t1).unwrap()).verdict, Verdict::Talvez);
        let two = mk(&[("+90(80-99) to maximum Life", 1), ("+40(36-45)% to Fire Resistance", 2)]);
        assert_eq!(triage(&parse(&two).unwrap()).verdict, Verdict::Promissor);
        let junk = mk(&[("+30(20-39) to maximum Life", 6), ("+10(8-12)% to Cold Resistance", 5)]);
        assert_eq!(triage(&parse(&junk).unwrap()).verdict, Verdict::Lixo);
    }
}

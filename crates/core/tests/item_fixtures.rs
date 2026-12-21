use exc_core::item::*;
use std::time::Instant;

macro_rules! fx {
    ($n:literal) => {
        include_str!(concat!("fixtures/items/", $n, ".txt"))
    };
}

const ALL: &[(&str, &str)] = &[
    ("currency", fx!("currency")),
    ("gem", fx!("gem")),
    ("uncut_gem", fx!("uncut_gem")),
    ("unique", fx!("unique")),
    ("rare_advanced", fx!("rare_advanced")),
    ("rare_simple", fx!("rare_simple")),
    ("magic", fx!("magic")),
    ("normal", fx!("normal")),
    ("waystone", fx!("waystone")),
    ("jewel", fx!("jewel")),
    ("flask", fx!("flask")),
    ("unidentified", fx!("unidentified")),
    ("charm", fx!("charm")),
    ("crlf_currency", fx!("crlf_currency")),
    ("real_ptbr_dagger", fx!("real_ptbr_rare_dagger")),
    ("real_ptbr_helmet", fx!("real_ptbr_unique_helmet")),
    ("real_ptbr_currency", fx!("real_ptbr_currency")),
    ("real_ptbr_gem", fx!("real_ptbr_gem")),
    ("real_ptbr_flask", fx!("real_ptbr_magic_flask")),
    ("real_ptbr_charm", fx!("real_ptbr_magic_charm")),
];

#[test]
fn all_fixtures_parse() {
    for (n, t) in ALL {
        parse(t).unwrap_or_else(|e| panic!("{n}: {e}"));
    }
}

#[test]
fn currency() {
    let i = parse(fx!("currency")).unwrap();
    assert_eq!(i.rarity, Rarity::Currency);
    assert_eq!(i.item_class, "Stackable Currency");
    assert_eq!(i.stack_size, Some((12, 20)));
    assert_eq!(i.price_name(), "Chaos Orb");
    assert!(i.mods.is_empty());
}

#[test]
fn crlf_and_unknown_sections() {
    let i = parse(fx!("crlf_currency")).unwrap();
    assert_eq!(i.base_type, "Divine Orb");
    assert_eq!(i.stack_size, Some((1234, 5000)));
}

#[test]
fn gem() {
    let i = parse(fx!("gem")).unwrap();
    assert_eq!(i.rarity, Rarity::Gem);
    assert_eq!(i.gem_level, Some(20));
    assert_eq!(i.quality, Some(20));
    assert_eq!(i.requirements.level, 70);
    assert_eq!(i.requirements.int, 100);
    assert_eq!(i.price_name(), "Fireball");
}

#[test]
fn uncut() {
    let i = parse(fx!("uncut_gem")).unwrap();
    assert_eq!(i.gem_level, Some(14));
    assert_eq!(i.price_name(), "Uncut Skill Gem");
}

#[test]
fn unique() {
    let i = parse(fx!("unique")).unwrap();
    assert_eq!(i.rarity, Rarity::Unique);
    assert_eq!(i.name, Some("Ventor's Gamble"));
    assert_eq!(i.base_type, "Gold Ring");
    assert_eq!(i.price_name(), "Ventor's Gamble");
    assert_eq!(i.requirements.level, 48);
    assert_eq!(i.item_level, Some(75));
    assert!(i.flags.corrupted);
    assert_eq!(i.mods_of(ModKind::Rune).count(), 1);
    assert_eq!(i.mods_of(ModKind::Explicit).count(), 2);
}

#[test]
fn rare_advanced() {
    let i = parse(fx!("rare_advanced")).unwrap();
    assert_eq!(i.price_name(), "Full Plate");
    assert_eq!(i.quality, Some(12));
    assert_eq!(i.socket_count, 2);
    assert_eq!(i.requirements.str_, 120);
    assert!(i.flags.sanctified);
    assert_eq!(i.mods.len(), 4);
    assert_eq!(i.mods[0].kind, ModKind::Implicit);
    let p = &i.mods[1];
    assert_eq!((p.kind, p.affix, p.tier, p.name), (ModKind::Explicit, Some(Affix::Prefix), Some(3), Some("Stalwart")));
    assert_eq!(p.tags, Some("Life"));
    assert_eq!(i.mods[2].affix, Some(Affix::Suffix));
    assert_eq!(i.mods[3].kind, ModKind::Desecrated);
}

#[test]
fn rare_simple() {
    let i = parse(fx!("rare_simple")).unwrap();
    assert!(i.flags.mirrored);
    assert_eq!(i.mods.len(), 3);
    assert!(i.mods.iter().all(|m| m.tier.is_none()));
}

#[test]
fn magic_normal() {
    let m = parse(fx!("magic")).unwrap();
    assert_eq!(m.rarity, Rarity::Magic);
    assert_eq!(m.name, None);
    assert_eq!(m.requirements.dex, 50);
    assert_eq!(m.mods.len(), 1);
    let n = parse(fx!("normal")).unwrap();
    assert_eq!(n.rarity, Rarity::Normal);
    assert_eq!((n.requirements.level, n.requirements.str_, n.requirements.dex), (50, 80, 40));
    assert_eq!(n.quality, Some(5));
}

#[test]
fn waystone() {
    let i = parse(fx!("waystone")).unwrap();
    assert_eq!(i.map_tier, Some(15));
    assert_eq!(i.item_level, Some(79));
    assert_eq!(i.mods.len(), 2);
}

#[test]
fn misc() {
    let u = parse(fx!("unidentified")).unwrap();
    assert!(u.flags.unidentified);
    assert_eq!(u.name, None);
    assert_eq!(u.base_type, "Lapis Amulet");
    let c = parse(fx!("charm")).unwrap();
    assert_eq!(c.mods_of(ModKind::Enchant).count(), 1);
    assert!(parse(fx!("jewel")).unwrap().mods.len() == 2);
    assert!(parse(fx!("flask")).unwrap().quality == Some(10));
}

#[test]
fn garbage_is_error_not_panic() {
    assert!(parse("").is_err());
    assert!(parse("hello world").is_err());
    assert!(parse("Rarity: Rare\n--------\n").is_err());
}

#[test]
#[ignore]
fn bench_parse() {
    const N: u32 = 100_000;
    for (n, t) in ALL {
        let s = Instant::now();
        for _ in 0..N {
            std::hint::black_box(parse(std::hint::black_box(t)).unwrap());
        }
        println!("{n:15} {:5} ns/parse", s.elapsed().as_nanos() / N as u128);
    }
}

#[test]
fn ptbr_dagger() {
    let i = parse(fx!("real_ptbr_rare_dagger")).unwrap();
    assert_eq!(i.lang, Lang::PtBr);
    assert_eq!((i.item_class, i.rarity), ("Adagas", Rarity::Rare));
    assert_eq!((i.name, i.base_type), (Some("Bisturi Temporal"), "Faca de Esfolar"));
    assert_eq!(i.item_level, Some(23));
    assert_eq!((i.requirements.level, i.requirements.str_, i.requirements.dex, i.requirements.int), (16, 0, 21, 16));
    assert_eq!(i.mods.len(), 5);
    assert_eq!(i.mods[0].kind, ModKind::Implicit);
    assert_eq!(i.mods[0].text, "Ganha 10(8-12) de vida por inimigo morto");
    assert_eq!(i.mods[0].tags, Some("Vida"));
    let p: Vec<_> = i.mods[1..4].iter().map(|m| (m.affix, m.tier, m.name)).collect();
    assert_eq!(
        p,
        [
            (Some(Affix::Prefix), Some(5), Some("Infusão")),
            (Some(Affix::Prefix), Some(7), Some("Serrilhado")),
            (Some(Affix::Prefix), Some(9), Some("Zumbidor")),
        ]
    );
    let s = &i.mods[4];
    assert_eq!((s.kind, s.affix, s.tier, s.name, s.tags), (ModKind::Explicit, Some(Affix::Suffix), Some(5), Some("do Brigão"), None));
}

#[test]
fn ptbr_helmet() {
    let i = parse(fx!("real_ptbr_unique_helmet")).unwrap();
    assert_eq!((i.lang, i.rarity, i.item_class), (Lang::PtBr, Rarity::Unique, "Elmos"));
    assert_eq!((i.name, i.base_type), (Some("Coroa de Espinhos"), "Coroa de Galhos"));
    assert_eq!(i.price_name(), "Coroa de Espinhos");
    assert_eq!(i.item_level, Some(21));
    assert_eq!(i.mods.len(), 4);
    assert!(i.mods.iter().all(|m| m.kind == ModKind::Unique && m.tier.is_none()));
    assert_eq!(i.mods[1].tags, None);
    assert!(i.mods.iter().all(|m| !m.text.contains("Erga") && !m.text.contains("espinhos têm")));
}

#[test]
fn ptbr_currency() {
    let i = parse(fx!("real_ptbr_currency")).unwrap();
    assert_eq!((i.lang, i.rarity, i.item_class), (Lang::PtBr, Rarity::Currency, "Moedas Empilháveis"));
    assert_eq!((i.name, i.base_type), (None, "Orbe Exaltado"));
    assert_eq!(i.stack_size, Some((4, 20)));
    assert!(i.mods.is_empty());
}

#[test]
fn ptbr_gem() {
    let i = parse(fx!("real_ptbr_gem")).unwrap();
    assert_eq!((i.rarity, i.base_type, i.gem_level), (Rarity::Gem, "Lâmina da Noite", Some(3)));
    assert_eq!((i.requirements.level, i.requirements.dex, i.requirements.int), (6, 9, 9));
    assert_eq!(i.socket_count, 2);
    assert!(i.mods.is_empty());
}

#[test]
fn ptbr_magic_flask_and_charm() {
    let f = parse(fx!("real_ptbr_magic_flask")).unwrap();
    assert_eq!((f.rarity, f.name, f.base_type), (Rarity::Magic, None, "Frasco de Vida Gigante Puro do Praticante"));
    assert_eq!((f.item_level, f.requirements.level), (Some(24), 23));
    assert_eq!(f.mods.len(), 2);
    assert_eq!((f.mods[0].affix, f.mods[0].tier), (Some(Affix::Prefix), Some(5)));
    assert_eq!((f.mods[1].affix, f.mods[1].tier), (Some(Affix::Suffix), Some(5)));
    let c = parse(fx!("real_ptbr_magic_charm")).unwrap();
    assert_eq!(c.quality, Some(8));
    assert_eq!(c.mods.len(), 3);
    assert_eq!(c.mods[0].kind, ModKind::Implicit);
    assert_eq!((c.mods[1].affix, c.mods[1].tier), (Some(Affix::Prefix), Some(8)));
    assert_eq!((c.mods[2].affix, c.mods[2].tier), (Some(Affix::Suffix), Some(5)));
}

#[test]
fn en_tolerates_no_space_before_paren() {
    let t = "Item Class: Rings\nRarity: Rare\nX\nGold Ring\n--------\nItem Level: 80\n--------\n{ Prefix Modifier \"Y\"(Tier: 4) — Life }\n+5 to maximum Life\n";
    let i = parse(t).unwrap();
    assert_eq!(i.lang, Lang::En);
    assert_eq!((i.mods[0].tier, i.mods[0].name), (Some(4), Some("Y")));
}

//! Tradução de itens pt-BR para texto de item do PoB em inglês (sem rede).

use exc_core::item;
use exc_core::names::NameMap;
use exc_core::pob_item::to_pob_text;
use exc_core::trade::StatDb;

const STATS_EN: &str = include_str!("fixtures/trade/stats_en.json");
const STATS_PT: &str = include_str!("fixtures/trade/stats_pt.json");
const DAGGER: &str = include_str!("fixtures/items/real_ptbr_rare_dagger.txt");
const HELMET: &str = include_str!("fixtures/items/real_ptbr_unique_helmet.txt");
const FLASK: &str = include_str!("fixtures/items/real_ptbr_magic_flask.txt");
const NAMES: &str = include_str!("fixtures/names/ee2_pt_items.ndjson");
const STATIC_PT: &str = include_str!("fixtures/names/static_br.json");
const STATIC_EN: &str = include_str!("fixtures/names/static_www.json");

fn run(text: &str) -> (String, Vec<String>) {
    let pt = StatDb::from_json("pt", STATS_PT).unwrap();
    let en = StatDb::from_json("en", STATS_EN).unwrap();
    let names = NameMap::from_sources("pt", NAMES, Some(STATIC_PT), Some(STATIC_EN)).unwrap();
    let it = item::parse(text).unwrap();
    to_pob_text(&it, &names, &pt, &en).unwrap()
}

#[test]
fn rare_dagger() {
    let (t, miss) = run(DAGGER);
    println!("{t}");
    assert!(miss.is_empty(), "{miss:?}");
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[0], "Rarity: RARE");
    assert_eq!(lines[1], "Bisturi Temporal");
    assert_eq!(lines[2], "Skinning Knife");
    for l in [
        "Item Level: 23",
        "Implicits: 1",
        "Gain 10 Life per enemy killed",
        "49% increased Elemental Damage with Attacks",
        "52% increased Physical Damage",
        "Adds 1 to 18 Lightning Damage",
        "Causes 37% increased Stun Buildup",
    ] {
        assert!(lines.contains(&l), "falta {l:?} em:\n{t}");
    }
    // implícito vem logo após a linha de contagem
    let i = lines.iter().position(|l| *l == "Implicits: 1").unwrap();
    assert_eq!(lines[i + 1], "Gain 10 Life per enemy killed");
}

#[test]
fn unique_helmet() {
    let (t, miss) = run(HELMET);
    println!("{t}");
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[0], "Rarity: UNIQUE");
    assert_eq!(lines[1], "Crown of Thorns");
    assert!(lines.contains(&"+100 to maximum Energy Shield"), "{t}");
    assert!(lines.contains(&"Lose 5 Life when you use a Skill"), "{t}");
    assert!(lines.contains(&"4 to 9 Physical Thorns damage"), "{t}");
    assert!(lines.contains(&"Pain Attunement"), "{t}");
    assert!(miss.is_empty(), "{miss:?}");
}

#[test]
fn magic_flask() {
    let (t, miss) = run(FLASK);
    println!("{t}");
    assert!(miss.is_empty(), "{miss:?}");
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[0], "Rarity: MAGIC");
    assert_eq!(lines[1], "Giant Life Flask");
    assert!(lines.contains(&"49% increased Recovery rate"));
    // "reduzidas" casa com o stat "increased" negado e volta como "reduced"
    assert!(lines.contains(&"20% reduced Charges per use"), "{t}");
}

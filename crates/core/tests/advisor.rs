use std::path::PathBuf;

use anyhow::Result;
use exc_core::advisor::*;
use exc_core::economy::PriceCache;
use exc_core::item::Item;
use exc_core::names::NameMap;

fn fx(n: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/advisor").join(n)
}

const DUMP: &str = include_str!("fixtures/advisor/dump_ptbr.txt");
const NAMES: &str = include_str!("fixtures/names/ee2_pt_items.ndjson");
const STATIC_PT: &str = include_str!("fixtures/names/static_br.json");
const STATIC_EN: &str = include_str!("fixtures/names/static_www.json");

fn names() -> NameMap {
    NameMap::from_sources("pt", NAMES, Some(STATIC_PT), Some(STATIC_EN)).unwrap()
}

struct Mock {
    calls: Vec<String>,
    div: Option<f64>,
}
impl TradeSource for Mock {
    fn quote(&mut self, it: &Item, _n: Option<&NameMap>) -> Result<Quote> {
        self.calls.push(it.base_type.to_string());
        Ok(Quote { min_div: self.div, median_div: self.div, total: 7, matched: 2, url: "https://x/y".into() })
    }
}

#[test]
fn splits_dump() {
    let v = split_items(DUMP);
    assert_eq!(v.len(), 6);
    assert!(v[0].starts_with("Classe do Item: Moedas"));
    assert!(v.iter().all(|c| c.starts_with("Classe do Item:")));
    // CRLF e item único
    assert_eq!(split_items("Item Class: Rings\r\nRarity: Rare\r\n\r\nItem Class: Belts\r\n").len(), 2);
}

#[test]
fn sell_offline_no_trade() {
    let cache = PriceCache::load(&fx("prices.json")).unwrap();
    let n = names();
    let r = evaluate(DUMP, &cache, Some(&n), None, None, &SellOpts::default());
    assert_eq!(r.lines.len(), 6);
    assert_eq!(r.trade_queries, 0);
    // Orbe Exaltado x4 = 4 ex (< 5 ex): lixo; ordenado primeiro por valor.
    assert_eq!(r.lines[0].verdict, Verdict::Lixo);
    assert!((r.lines[0].exalted.unwrap() - 4.0).abs() < 0.01);
    assert_eq!(r.n_unknown, 4);
    assert_eq!(r.n_sell, 0);
}

#[test]
fn sell_with_mock_trade_and_plan() {
    let cache = PriceCache::load(&fx("prices.json")).unwrap();
    let n = names();
    let plan = BuildPlan::load(&fx("plan.json")).unwrap();
    let mut m = Mock { calls: vec![], div: Some(1.0) };
    let r = evaluate(DUMP, &cache, Some(&n), Some(&plan), Some(&mut m), &SellOpts { min_sell_ex: 5.0, max_trade: 2 });
    assert_eq!(r.trade_queries, 2);
    // Rare primeiro na ordem de consultas.
    assert_eq!(m.calls[0], "Faca de Esfolar");
    let dagger = r.lines.iter().find(|l| l.source == Some("trade") && l.verdict == Verdict::Guardar);
    assert!(dagger.is_some(), "adaga raro marcada GUARDAR pelo plano: {:#?}", r.lines);
    let helmet = r.lines.iter().find(|l| l.name.contains("Crown")).unwrap();
    assert_eq!(helmet.verdict, Verdict::Guardar);
    assert!(r.lines.iter().any(|l| l.note == "limite de trade"));
    // Sem plano: raro de 300 ex vira VENDER.
    let mut m = Mock { calls: vec![], div: Some(1.0) };
    let r = evaluate(DUMP, &cache, Some(&n), None, Some(&mut m), &SellOpts { min_sell_ex: 5.0, max_trade: 1 });
    assert_eq!(r.n_sell, 1);
    assert!((r.sell_ex - 300.0).abs() < 0.01);
}

#[test]
fn shop_with_mock() {
    let cache = PriceCache::load(&fx("prices.json")).unwrap();
    let n = names();
    let plan = BuildPlan::load(&fx("plan.json")).unwrap();
    let mut m = Mock { calls: vec![], div: Some(0.5) };
    let r = shop(&plan, &cache, Some(&n), Some(&mut m), Some(100.0));
    assert_eq!(r.lines.len(), 3);
    assert_eq!(m.calls.len(), 2);
    assert_eq!(r.lines[0].name, "Crown of Thorns");
    // 0,002667 + 0,5 + 0,5 div
    assert!((r.total_div - 1.002667).abs() < 1e-6);
    assert!((r.missing_ex.unwrap() - (r.total_ex - 100.0)).abs() < 1e-9);
    assert_eq!(r.unpriced, 0);
}

#[test]
fn base_query_item_parses() {
    let t = base_query_text("Siege Helmet", Some(75));
    let it = exc_core::item::parse(&t).unwrap();
    assert_eq!(it.base_type, "Siege Helmet");
    assert_eq!(it.item_level, Some(75));
}

#[test]
fn plan_formats() {
    let p = BuildPlan::from_json(r#"{"uniques":["A"],"bases":["B",{"base":"C","min_ilvl":70}]}"#).unwrap();
    assert_eq!(p.bases[1].min_ilvl(), Some(70));
    assert_eq!(p.bases[0].name(), "B");
}

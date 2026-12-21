//! Testes do preditor local de preço: dados sintéticos com preço conhecido, amostra real de /fetch,
//! persistência e backtest. Sem rede.

use std::path::PathBuf;

use exc_core::item;
use exc_core::pricemodel::{self, Params, PriceStore, Query};
use exc_core::trade::{Rates, StatDb};
use serde_json::{json, Value};

const REAL_FETCH: &str = include_str!("fixtures/pricemodel/fetch_rings.json");
const STATS_PT: &str = include_str!("fixtures/trade/stats_pt.json");
const DAGGER: &str = include_str!("fixtures/items/real_ptbr_rare_dagger.txt");

const LIFE: &str = "explicit.stat_3299347043";
const FIRE: &str = "explicit.stat_3372524247";
const COLD: &str = "explicit.stat_4220027924";
const LIGHT: &str = "explicit.stat_1671376347";

fn rates() -> Rates {
    Rates { exalted_per_divine: 100.0, chaos_per_divine: 20.0, others: [("regal".to_string(), 0.02)].into() }
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next()
    }
}

/// Mods "lixo" (sem efeito no preço sintético): (id, texto, min, max)
const JUNK: &[(&str, &str, f64, f64)] = &[
    ("explicit.stat_803737631", "+{} to [Accuracy|Accuracy] Rating", 50.0, 350.0),
    ("explicit.stat_1263695895", "{}% increased [LightRadius|Light Radius]", 5.0, 15.0),
    ("explicit.stat_1368271171", "Gain {} Mana per enemy killed", 2.0, 6.0),
    ("explicit.stat_789117908", "{}% increased Mana Regeneration Rate", 10.0, 50.0),
    ("explicit.stat_3917489142", "{}% increased [ItemRarity|Rarity of Items] found", 5.0, 25.0),
    ("explicit.stat_2144192055", "+{} to [Evasion] Rating", 20.0, 120.0),
];

fn listing(id: u64, class_base: &str, ilvl: u32, mods: &[(String, String)], price_ex: f64, seller: u64, extra_item: Value) -> Value {
    let lines: Vec<Value> = mods
        .iter()
        .map(|(sid, desc)| json!({"description": desc, "domain": "explicit", "hash": format!("stat.{sid}"), "mods": [{"name": "x", "tier": "P3", "level": 30}]}))
        .collect();
    let hashes: Vec<Value> = mods.iter().enumerate().map(|(i, (sid, _))| json!([sid, [i]])).collect();
    let mut item = json!({
        "baseType": class_base, "typeLine": class_base, "rarity": "Rare", "ilvl": ilvl,
        "explicitMods": lines, "extended": {"hashes": {"explicit": hashes}}
    });
    if let (Some(o), Some(e)) = (item.as_object_mut(), extra_item.as_object()) {
        for (k, v) in e {
            o.insert(k.clone(), v.clone());
        }
    }
    json!({
        "id": format!("L{id:016x}"),
        "listing": {"price": {"type": "~price", "amount": price_ex, "currency": "exalted"}, "account": {"name": format!("seller{seller}")}},
        "item": item
    })
}

fn fmt(desc: &str, v: f64) -> String {
    desc.replace("{}", &format!("{}", v.round()))
}

/// Anel sintético; devolve (anúncio, preço em exalted). Preço = f(vida, resistências) + ruído.
fn synth_ring(g: &mut Lcg, id: u64) -> Value {
    let mut mods: Vec<(String, String)> = Vec::new();
    let mut price = 3.0;
    if g.next() < 0.45 {
        let v = g.range(30.0, 99.0);
        price *= 1.0 + 15.0 * (v / 99.0).powi(4);
        mods.push((LIFE.into(), fmt("+{} to maximum Life", v)));
    }
    for (sid, name) in [(FIRE, "Fire"), (COLD, "Cold"), (LIGHT, "Lightning")] {
        if g.next() < 0.4 {
            let v = g.range(10.0, 45.0);
            price *= 1.0 + 0.5 * (v / 45.0).powi(2);
            mods.push((sid.into(), fmt(&format!("+{{}}% to [Resistances|{name} Resistance]"), v)));
        }
    }
    // 1-3 mods lixo
    let nj = 1 + (g.next() * 3.0) as usize;
    for _ in 0..nj {
        let (sid, d, lo, hi) = JUNK[(g.next() * JUNK.len() as f64) as usize % JUNK.len()];
        if mods.iter().any(|(s, _)| s == sid) {
            continue;
        }
        mods.push((sid.into(), fmt(d, g.range(lo, hi))));
    }
    price *= (g.range(-0.25, 0.25)).exp();
    // 5% de iscas: preço 1 exalted fixo
    let bait = g.next() < 0.05;
    let seller = (g.next() * 400.0) as u64;
    let base = ["Pearl Ring", "Topaz Ring", "Gold Ring"][(g.next() * 3.0) as usize % 3];
    listing(id, base, 70 + (g.next() * 14.0) as u32, &mods, if bait { 1.0 } else { price.max(1.5) }, seller, json!({}))
}

fn synth_store(n: usize, seed: u64) -> PriceStore {
    let s = PriceStore::in_memory("Test", rates(), Params::default());
    let mut g = Lcg(seed);
    for i in 0..n {
        s.ingest_listing(Some("accessory.ring"), &synth_ring(&mut g, i as u64));
    }
    s
}

fn q(stats: &[(&str, f64)]) -> Query {
    Query {
        class: "accessory.ring".into(),
        base: Some("Pearl Ring".into()),
        ilvl: Some(80),
        corrupted: false,
        instant: None,
        stats: stats.iter().map(|(s, v)| (s.to_string(), *v)).collect(),
    }
}

#[test]
fn good_ring_ranks_above_junk_ring() {
    let s = synth_store(3000, 7);
    let good = s.predict_query(&q(&[(LIFE, 95.0), (FIRE, 42.0), (COLD, 40.0), ("explicit.stat_803737631", 200.0)])).expect("good");
    let junk = s.predict_query(&q(&[("explicit.stat_1263695895", 10.0), ("explicit.stat_1368271171", 4.0)])).expect("junk");
    let mid = s.predict_query(&q(&[(LIFE, 45.0), ("explicit.stat_803737631", 200.0)])).expect("mid");
    eprintln!("good {:?}\njunk {:?}\nmid {:?}", good, junk, mid);
    assert!(good.divine > 5.0 * junk.divine, "good {} junk {}", good.divine, junk.divine);
    assert!(good.divine > mid.divine && mid.divine > junk.divine);
    // Verdade (sem ruído): bom ~ 3*(1+15*.85)*(1.4)^2 ex = ~83 ex = 0,83 div; lixo ~ 3 ex = 0,03 div.
    assert!((0.4..1.7).contains(&good.divine), "{}", good.divine);
    assert!((0.01..0.08).contains(&junk.divine), "{}", junk.divine);
    assert!(good.confidence > 0.3 && junk.confidence > 0.3);
    assert!(good.low <= good.divine && good.divine <= good.high);
}

#[test]
fn unknown_class_or_too_little_data_gives_none() {
    let s = synth_store(300, 3);
    let mut bad = q(&[(LIFE, 90.0)]);
    bad.class = "weapon.bow".into();
    assert!(s.predict_query(&bad).is_none());
    let empty = PriceStore::in_memory("Test", rates(), Params::default());
    assert!(empty.predict_query(&q(&[(LIFE, 90.0)])).is_none());
}

#[test]
fn backtest_is_trustworthy_on_structured_data() {
    let s = synth_store(4000, 11);
    let rep = s.backtest_with(600);
    eprintln!("{}", rep.summary());
    let c = rep.class("accessory.ring").unwrap();
    assert!(c.predicted * 10 >= c.evaluated * 9, "cobertura baixa");
    assert!(c.within_2x > 0.75, "<2x = {}", c.within_2x);
    // Confiança alta deve ser pelo menos tão boa quanto a média.
    let hi = c.buckets.iter().rev().find(|b| b.n >= 50).unwrap();
    assert!(hi.within_2x + 0.02 >= c.within_2x);
    assert!(rep.min_confidence("accessory.ring", 0.7, 50).is_some());
    assert!(rep.class("*").is_some());
}

#[test]
fn real_fetch_sample_is_parsed() {
    let body: Value = serde_json::from_str(REAL_FETCH).unwrap();
    let s = PriceStore::in_memory("Conquerors of Wraeclast", rates(), Params::default());
    assert_eq!(s.ingest_fetch(Some("accessory.ring"), &body), 10);
    // Mesmos anúncios de novo: nada entra.
    assert_eq!(s.ingest_fetch(Some("accessory.ring"), &body), 0);
    assert_eq!(s.len(), 10);
    assert_eq!(s.class_counts(), vec![("accessory.ring".to_string(), 10)]);
    // Sem dica de classe, a base já vista resolve a classe; base nova é descartada.
    let first = &body["result"][0];
    let mut again = first.clone();
    again["id"] = json!("outro");
    assert!(s.ingest_listing(None, &again));
    again["id"] = json!("mais um");
    again["item"]["baseType"] = json!("Base Desconhecida");
    assert!(!s.ingest_listing(None, &again));
    // Só 11 anúncios: poucos vizinhos para prever com a consulta de um item real.
    let p = s.predict_query(&Query {
        class: "accessory.ring".into(),
        base: Some("Pearl Ring".into()),
        ilvl: Some(80),
        corrupted: false,
        instant: None,
        stats: vec![(LIFE.into(), 83.0), (FIRE.into(), 25.0)],
    });
    if let Some(p) = p {
        assert!(p.divine > 0.0 && p.confidence < 0.8);
    }
}

#[test]
fn real_sample_values_and_prices() {
    // Confere o parser contra o anúncio 1 do fixture (Mind Band: vida 83, fogo 25, ...), via arquivo.
    let dir = tmp_dir("real");
    let path = dir.join("l.jsonl");
    let body: Value = serde_json::from_str(REAL_FETCH).unwrap();
    {
        let s = PriceStore::open_at(&path, "Conquerors of Wraeclast", rates(), Params::default());
        assert_eq!(s.ingest_fetch(Some("accessory.ring"), &body), 10);
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(first["b"], "Pearl Ring");
    assert_eq!(first["l"], 65);
    assert_eq!(first["u"], "regal");
    assert_eq!(first["a"], 1.0);
    let stats = first["s"].as_array().unwrap();
    let find = |id: &str| stats.iter().find(|s| s[0] == id).unwrap_or_else(|| panic!("falta {id}"));
    assert_eq!(find(LIFE)[1], 83.0);
    assert_eq!(find(LIFE)[2], 3); // P3
    assert_eq!(find(FIRE)[1], 25.0);
    assert_eq!(find("explicit.stat_1573130764")[1], 12.5); // "Adds 11 to 14" -> média
    assert_eq!(stats.len(), 4); // o implícito (cast speed) não entra
    // 1 regal = 0,02 div nas taxas do teste
    assert!((first["d"].as_f64().unwrap() - 0.02).abs() < 1e-6);
    let _ = std::fs::remove_dir_all(dir);
}

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("exc_pm_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn persistence_roundtrip_and_cap() {
    let dir = tmp_dir("persist");
    let path = dir.join("l.jsonl");
    let params = Params { cap: 200, ..Params::default() };
    let mut g = Lcg(5);
    {
        let s = PriceStore::open_at(&path, "Test", rates(), params.clone());
        for i in 0..150 {
            s.ingest_listing(Some("accessory.ring"), &synth_ring(&mut g, i));
        }
        assert_eq!(s.len(), 150);
    }
    // Reabrir carrega tudo; repetir os mesmos ids não duplica.
    let s = PriceStore::open_at(&path, "Test", rates(), params.clone());
    assert_eq!(s.len(), 150);
    let mut g2 = Lcg(5);
    for i in 0..150 {
        assert!(!s.ingest_listing(Some("accessory.ring"), &synth_ring(&mut g2, i)));
    }
    // Passou do teto (200 + 25%): compacta de volta para o teto, descartando os mais antigos.
    for i in 150..400 {
        s.ingest_listing(Some("accessory.ring"), &synth_ring(&mut g, i));
    }
    assert!(s.len() >= 200 && s.len() <= 250, "len {}", s.len());
    drop(s);
    let s = PriceStore::open_at(&path, "Test", rates(), params);
    assert!(s.len() >= 200 && s.len() <= 250, "reaberto {}", s.len());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn load_is_fast() {
    let dir = tmp_dir("load");
    let path = dir.join("l.jsonl");
    let mut g = Lcg(9);
    {
        let s = PriceStore::open_at(&path, "Test", rates(), Params::default());
        for i in 0..50_000 {
            s.ingest_listing(Some("accessory.ring"), &synth_ring(&mut g, i));
        }
    }
    let t = std::time::Instant::now();
    let s = PriceStore::open_at(&path, "Test", rates(), Params::default());
    let load = t.elapsed();
    assert_eq!(s.len(), 50_000);
    let t = std::time::Instant::now();
    let p = s.predict_query(&q(&[(LIFE, 95.0), (FIRE, 42.0)])).unwrap();
    let first = t.elapsed();
    let t = std::time::Instant::now();
    let _ = s.predict_query(&q(&[(LIFE, 60.0), (COLD, 30.0)])).unwrap();
    let warm = t.elapsed();
    eprintln!("carga 50k: {load:?}; 1a previsão (monta modelo): {first:?}; seguinte: {warm:?}; {}", p.basis);
    assert!(load.as_millis() < 400, "carga lenta: {load:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn item_to_query_and_prediction() {
    // Item real pt-BR (adaga) -> ids do trade -> previsão com dados sintéticos da mesma classe.
    let stats = StatDb::from_json("pt", STATS_PT).unwrap();
    let it = item::parse(DAGGER).unwrap();
    let qy = pricemodel::query_for(&it, None, &stats).expect("query");
    assert_eq!(qy.class, "weapon.dagger");
    assert!(qy.stats.len() >= 3, "{:?}", qy.stats);
    let s = PriceStore::in_memory("Test", rates(), Params::default());
    let mut g = Lcg(21);
    // Anúncios: cada mod do item presente com probabilidade 50%; preço sobe com a quantidade de mods.
    for i in 0..400u64 {
        let mut mods = Vec::new();
        let mut price = 5.0;
        for (id, v) in &qy.stats {
            if g.next() < 0.5 {
                mods.push((id.clone(), format!("+{} to something", (v * g.range(0.8, 1.2)).round())));
                price *= 2.0;
            }
        }
        if mods.is_empty() {
            continue;
        }
        let raw = listing(i, "Glass Shank", 80, &mods, price, i, json!({}));
        s.ingest_listing(Some("Daggers"), &raw);
    }
    let p = s.predict(&it, None, &stats).expect("previsão");
    eprintln!("{p:?}");
    assert!(p.divine > 0.0 && p.neighbors >= 5);
}

#[test]
fn sink_filters_league_and_feeds_store() {
    use exc_core::trade::ListingSink;
    let s = PriceStore::in_memory("Liga A", rates(), Params::default());
    let sink: Box<dyn ListingSink> = Box::new(s.sink());
    let body: Value = serde_json::from_str(REAL_FETCH).unwrap();
    for r in body["result"].as_array().unwrap() {
        sink.record("Outra Liga", Some("accessory.ring"), r);
    }
    assert_eq!(s.len(), 0);
    for r in body["result"].as_array().unwrap() {
        sink.record("liga a", Some("accessory.ring"), r);
    }
    assert_eq!(s.len(), 10);
}

#[test]
fn noise_prices_do_not_look_trustworthy() {
    // Preço independente dos mods (log-normal larga): o modelo não deve se declarar confiável.
    let s = PriceStore::in_memory("Test", rates(), Params::default());
    let mut g = Lcg(99);
    for i in 0..3000u64 {
        let mut r = synth_ring(&mut g, i);
        let noisy = (g.range(-2.0, 2.0) + 2.0).exp() * 2.0;
        r["listing"]["price"]["amount"] = json!(noisy);
        s.ingest_listing(Some("accessory.ring"), &r);
    }
    let rep = s.backtest_with(500);
    eprintln!("{}", rep.summary());
    let c = rep.class("accessory.ring").unwrap();
    assert!(c.within_2x < 0.7, "<2x = {}", c.within_2x);
    // Nenhuma meta de 80% deve ser alcançável por alguma faixa com amostra razoável.
    assert!(rep.min_confidence("accessory.ring", 0.8, 30).is_none());
}

#[test]
fn listing_type_is_parsed_and_like_for_like_wins() {
    use exc_core::pricemodel::{Params, parse_listing};
    let mk = |id: u64, price: f64, fee: Option<u64>, status: Option<&str>| {
        let mods = [(LIFE.to_string(), "+80 to maximum Life".to_string()), (FIRE.to_string(), "+25% to Fire Resistance".to_string())];
        let mut v = listing(id, "Pearl Ring", 80, &mods, price, id, json!({}));
        if let Some(f) = fee {
            v["listing"]["fee"] = json!(f);
        }
        if let Some(s) = status {
            v["listing"]["account"]["online"] = json!({"league": "L", "status": s});
        }
        v
    };
    let a = parse_listing(&mk(1, 10.0, Some(250), None), Some("accessory.ring")).unwrap();
    assert!(a.instant && a.fee == 250 && !a.afk);
    let b = parse_listing(&mk(2, 10.0, None, Some("afk")), Some("accessory.ring")).unwrap();
    assert!(!b.instant && b.afk);

    // Mesmos mods: instantâneas custam 10 ex, sussurros 30 ex. A consulta decide qual vale mais.
    let s = PriceStore::in_memory("Test", rates(), Params::default());
    for i in 0..12u64 {
        s.ingest_listing(Some("accessory.ring"), &mk(100 + i, 10.0 + i as f64 * 0.1, Some(100), None));
        s.ingest_listing(Some("accessory.ring"), &mk(200 + i, 30.0 + i as f64 * 0.1, None, Some("online")));
    }
    let mut query = q(&[(LIFE, 80.0), (FIRE, 25.0)]);
    query.instant = Some(true);
    let ib = s.predict_query(&query).unwrap().divine;
    query.instant = Some(false);
    let ws = s.predict_query(&query).unwrap().divine;
    assert!(ws > ib * 1.5, "sussurro {ws} deveria ficar bem acima da instantânea {ib}");
}

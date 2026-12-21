//! Testes do matcher de stats e do plano de busca do trade2 (sem rede, exceto os `#[ignore]`).

use exc_core::item::{self, ModKind};
use exc_core::names::NameMap;
use exc_core::trade::{self, normalize, StatDb, TradeOpts};

const STATS_EN: &str = include_str!("fixtures/trade/stats_en.json");
const STATS_PT: &str = include_str!("fixtures/trade/stats_pt.json");
const DAGGER: &str = include_str!("fixtures/items/real_ptbr_rare_dagger.txt");
const FLASK: &str = include_str!("fixtures/items/real_ptbr_magic_flask.txt");
const CHARM: &str = include_str!("fixtures/items/real_ptbr_magic_charm.txt");
const NAMES: &str = include_str!("fixtures/names/ee2_pt_items.ndjson");
const STATIC_PT: &str = include_str!("fixtures/names/static_br.json");
const STATIC_EN: &str = include_str!("fixtures/names/static_www.json");

fn pt() -> StatDb {
    StatDb::from_json("pt", STATS_PT).unwrap()
}
fn en() -> StatDb {
    StatDb::from_json("en", STATS_EN).unwrap()
}
fn names() -> NameMap {
    NameMap::from_sources("pt", NAMES, Some(STATIC_PT), Some(STATIC_EN)).unwrap()
}

#[test]
fn normalize_strips_ranges_signs_and_numbers() {
    let n = normalize("Dano físico aumentado em 52(50-64)%", false, true);
    assert_eq!(n.key, "dano físico aumentado em #%");
    assert_eq!(n.nums, vec![52.0]);

    let n = normalize("Adiciona de 1 a 18(13-19) de dano elétrico", false, true);
    assert_eq!(n.key, "adiciona de # a # de dano elétrico");
    assert_eq!(n.nums, vec![1.0, 18.0]);

    let n = normalize("+12(10-15) to maximum Life", false, false);
    assert_eq!(n.key, "# to maximum life");
    assert_eq!(n.nums, vec![12.0]);

    let n = normalize("-5% to Fire Resistance", false, false);
    assert_eq!(n.key, "#% to fire resistance");
    assert_eq!(n.nums, vec![-5.0]);

    // Decimal com vírgula (pt) e milhar (en).
    assert_eq!(normalize("Dura 3,20 segundos", false, true).nums, vec![3.2]);
    assert_eq!(normalize("+1,250 to Armour", false, false).nums, vec![1250.0]);

    // Template: '#' é o marcador, sinal removido, espaços colapsados.
    assert_eq!(normalize("+#% to  Fire Resistance", true, false).key, "#% to fire resistance");
}

#[test]
fn pt_dagger_mods_all_match() {
    let db = pt();
    let it = item::parse(DAGGER).unwrap();
    let explicit: Vec<_> = it.mods_of(ModKind::Explicit).collect();
    assert_eq!(explicit.len(), 4);
    let want = [
        ("explicit.stat_387439868", 49.0),
        ("explicit.stat_1509134228", 52.0),
        ("explicit.stat_3336890334", 9.5), // média de 1 e 18
        ("explicit.stat_791928121", 37.0),
    ];
    for (m, (id, v)) in explicit.iter().zip(want) {
        let r = db.find(m.text, m.kind).unwrap_or_else(|| panic!("sem par: {}", m.text));
        assert_eq!(r.id, id, "{}", m.text);
        assert!((r.value - v).abs() < 1e-9, "{}: {}", m.text, r.value);
        assert!(!r.negated);
    }
    // Implícito casa com o prefixo implicit.
    let imp = it.mods_of(ModKind::Implicit).next().unwrap();
    assert_eq!(db.find(imp.text, imp.kind).unwrap().id, "implicit.stat_3695891184");
}

#[test]
fn pt_flask_and_charm_mods_match() {
    let db = pt();
    let f = item::parse(FLASK).unwrap();
    let ids: Vec<_> = f.mods.iter().map(|m| db.find(m.text, m.kind)).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].as_ref().unwrap().id, "explicit.stat_173226756");
    // "reduzidas" -> stat "aumentadas" com valor negativo.
    let r = ids[1].as_ref().unwrap();
    assert_eq!(r.id, "explicit.stat_388617051");
    assert!(r.negated);
    assert_eq!(r.value, 20.0);

    let c = item::parse(CHARM).unwrap();
    let ex: Vec<_> = c.mods_of(ModKind::Explicit).map(|m| db.find(m.text, m.kind).unwrap()).collect();
    assert_eq!(ex[0].id, "explicit.stat_2365392475");
    assert_eq!(ex[0].value, 9.0);
    assert_eq!(ex[1].id, "explicit.stat_3196823591");
    assert_eq!(ex[1].value, 33.0);
}

#[test]
fn english_mods_match() {
    let db = en();
    let cases = [
        ("+12(10-15) to maximum Life", "explicit.stat_3299347043", 12.0),
        ("+35% to Fire Resistance", "explicit.stat_3372524247", 35.0),
        ("-12% to Fire Resistance", "explicit.stat_3372524247", -12.0),
        ("+1 to Level of all Melee Skills", "explicit.stat_9187492", 1.0),
        ("15(10-20)% increased Attack Speed", "explicit.stat_681332047", 15.0),
        ("Adds 1 to 18(13-19) Lightning Damage", "explicit.stat_3336890334", 9.5),
        ("+10 to Strength", "explicit.stat_4080418644", 10.0),
        ("Gain 9 Life per enemy killed", "explicit.stat_3695891184", 9.0),
    ];
    for (t, id, v) in cases {
        let r = db.find(t, ModKind::Explicit).unwrap_or_else(|| panic!("sem par: {t}"));
        assert_eq!(r.id, id, "{t}");
        assert!((r.value - v).abs() < 1e-9, "{t}: {}", r.value);
    }
    let r = db.find("20(18-20)% reduced Charges per use", ModKind::Explicit).unwrap();
    assert!(r.negated);
    assert_eq!(r.id, "explicit.stat_388617051");
    assert!(db.find("This mod does not exist anywhere", ModKind::Explicit).is_none());
}

#[test]
fn kind_selects_prefix_and_falls_back() {
    let db = en();
    assert_eq!(db.find("Gain 9 Life per enemy killed", ModKind::Implicit).unwrap().id, "implicit.stat_3695891184");
    assert_eq!(db.find("Gain 9 Life per enemy killed", ModKind::Fractured).unwrap().id, "fractured.stat_3695891184");
    // Unique usa explicit.
    assert_eq!(db.find("+5 to Strength", ModKind::Unique).unwrap().id, "explicit.stat_4080418644");
}

#[test]
fn cache_roundtrip() {
    let db = pt();
    let dir = std::env::temp_dir().join(format!("exc-trade-stats-{}", std::process::id()));
    let path = dir.join("trade_stats_pt.json");
    db.save(&path).unwrap();
    let l = StatDb::load(&path).unwrap();
    assert_eq!(l.len(), db.len());
    assert_eq!(l.find("Dano físico aumentado em 10%", ModKind::Explicit).unwrap().id, "explicit.stat_1509134228");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dagger_plan_query() {
    let it = item::parse(DAGGER).unwrap();
    let nm = names();
    let opts = TradeOpts::default();
    let p = trade::plan(&it, Some(&nm), &pt(), &opts, 0).unwrap();
    assert_eq!(p.type_en.as_deref(), Some("Skinning Knife"));
    assert_eq!(p.matched.len(), 4);
    assert!(p.unmatched.is_empty());
    assert_eq!(p.ignored, 1); // o implícito
    let q = &p.query["query"];
    assert_eq!(q["type"], "Skinning Knife");
    assert_eq!(q["status"]["option"], "securable");
    assert_eq!(p.query["sort"]["price"], "asc");
    let f = q["stats"][0]["filters"].as_array().unwrap();
    assert_eq!(f.len(), 4);
    // 90% de 52 = 46,8 -> 47; média 9,5 * 0,9 = 8,55
    let phys = f.iter().find(|x| x["id"] == "explicit.stat_1509134228").unwrap();
    assert_eq!(phys["value"]["min"], 47.0);
    let lt = f.iter().find(|x| x["id"] == "explicit.stat_3336890334").unwrap();
    assert_eq!(lt["value"]["min"], 8.55);
    assert_eq!(q["filters"]["misc_filters"]["filters"]["corrupted"]["option"], "false");
    // Rare com mods casados: sem ilvl; relax 1 troca base por categoria.
    assert!(q["filters"].get("type_filters").is_none());
    let p1 = trade::plan(&it, Some(&nm), &pt(), &opts, 1).unwrap();
    assert!(p1.query["query"].get("type").is_none());
    assert_eq!(p1.query["query"]["filters"]["type_filters"]["filters"]["category"]["option"], "weapon.dagger");
}

#[test]
fn flask_plan_uses_stripped_base_and_negative_bound() {
    let it = item::parse(FLASK).unwrap();
    let nm = names();
    let p = trade::plan(&it, Some(&nm), &pt(), &TradeOpts::default(), 0).unwrap();
    // Se a base "Frasco de Vida Gigante" estiver no mapa, vira "type"; senão cai na categoria.
    match p.type_en.as_deref() {
        Some(t) => assert!(t.contains("Life Flask"), "{t}"),
        None => assert_eq!(p.query["query"]["filters"]["type_filters"]["filters"]["category"]["option"], "flask.life"),
    }
    let f = p.query["query"]["stats"][0]["filters"].as_array().unwrap();
    let charges = f.iter().find(|x| x["id"] == "explicit.stat_388617051").unwrap();
    // reduzido 20%: pelo menos tão bom = max de -18
    assert_eq!(charges["value"]["max"], -18.0);
    assert!(charges["value"].get("min").is_none());
}

#[test]
fn offline_url_is_stable_gzip_id() {
    let it = item::parse(DAGGER).unwrap();
    let nm = names();
    let (url, _) = trade::url_for(&it, Some(&nm), &pt(), "Conquerors of Wraeclast", &TradeOpts::default()).unwrap();
    assert!(url.starts_with("https://www.pathofexile.com/trade2/search/poe2/Conquerors%20of%20Wraeclast/H4sI"), "{url}");
}

/// Taxa de acerto com o `data/stats` completo (usa o cache em disco ou baixa).
#[test]
#[ignore = "usa a rede/cache em disco"]
fn live_match_rate_real_captures() {
    let db = StatDb::load_or_fetch("pt").unwrap();
    let mut total = 0;
    let mut hit = 0;
    for src in [DAGGER, FLASK, CHARM] {
        let it = item::parse(src).unwrap();
        for m in &it.mods {
            total += 1;
            match db.find(m.text, m.kind) {
                Some(_) => hit += 1,
                None => eprintln!("sem par: {}", m.text),
            }
        }
    }
    eprintln!("match {hit}/{total}; chaves={} ambíguas={}", db.len(), db.ambiguous());
    assert_eq!(hit, total);
}

/// Preço real da adaga (uma busca + um fetch no trade2).
#[test]
#[ignore = "usa a rede"]
fn live_price_real_dagger() {
    let it = item::parse(DAGGER).unwrap();
    let nm = NameMap::load(&exc_core::names::default_names_path("pt")).unwrap_or_else(|_| names());
    let e = trade::price_item(&it, Some(&nm), "Conquerors of Wraeclast").unwrap();
    eprintln!("{} anúncios, mín {:?} {:?}, url {}", e.total, e.min_amount, e.min_currency, e.url);
    assert_eq!(e.matched, 4);
}

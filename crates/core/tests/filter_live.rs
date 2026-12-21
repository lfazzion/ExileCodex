//! Geração real com o cache de preços local e o NeverSink (baixa se preciso).
//! Ignorado por padrão: `cargo test -p exc-core --test filter_live -- --ignored --nocapture`.

use exc_core::economy::{PriceCache, default_cache_path};
use exc_core::filter::{FilterFile, FilterOptions, KNOWN_KEYWORDS, generate};

#[test]
#[ignore]
fn live_generation() {
    let cache = PriceCache::load(&default_cache_path()).expect("rode `exc sync` antes");
    let opt = FilterOptions {
        build_bases: vec!["Vaal Regalia".into(), "Sapphire Ring".into()],
        build_uniques: vec!["Kalandra's Touch".into()],
        ..FilterOptions::default()
    };
    let out = std::env::temp_dir().join("exilecodex_live.filter");
    let r = generate(2, None, &cache, &opt, &out).unwrap();
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
    for l in &r.moves.log { println!("{l}"); }
    let f = FilterFile::parse(&std::fs::read_to_string(&out).unwrap());
    for k in f.keywords() {
        assert!(KNOWN_KEYWORDS.contains(&k.as_str()), "{k}");
    }
    assert_eq!(f.show_count(), r.show_blocks);
}

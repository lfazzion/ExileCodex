//! Geração do filtro: sintaxe preservada, contagem de blocos e re-tier.

use std::path::PathBuf;

use exc_core::economy::PriceCache;
use exc_core::filter::{FilterFile, FilterOptions, KNOWN_KEYWORDS, generate_text};

fn fx(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/filter").join(name)
}

fn opts() -> FilterOptions {
    FilterOptions {
        build_bases: vec!["Vaal Regalia".into(), "Sapphire Ring".into()],
        build_uniques: vec!["Gem Of Doom".into()],
        ..FilterOptions::default()
    }
}

fn check_syntax(f: &FilterFile) {
    let known: std::collections::HashSet<&str> = KNOWN_KEYWORDS.iter().copied().collect();
    for k in f.keywords() {
        assert!(known.contains(k.as_str()), "palavra-chave desconhecida: {k}");
    }
}

#[test]
fn mini_retier_and_roundtrip() {
    let src = std::fs::read_to_string(fx("mini.filter")).unwrap();
    let cache = PriceCache::load(&fx("prices.json")).unwrap();
    let before = FilterFile::parse(&src);
    let (out, moves, hl, _) = generate_text(&src, &cache, &opts());
    let after = FilterFile::parse(&out);
    check_syntax(&after);
    // 3 blocos novos (bases, únicos, caros) e nenhum bloco do original some
    assert_eq!(after.block_count(), before.block_count() + 3);
    assert_eq!(after.hide_count(), before.hide_count());
    assert_eq!(after.show_count(), before.show_count() + 3);
    assert_eq!(hl.build_bases, 2);
    assert_eq!(hl.build_uniques, 1);
    assert!(moves.currency_like > 0, "{moves:?}");
    assert!(out.contains("Newbase Axe"), "base de único valioso desconhecida deve entrar");
    // Ring: único mais caro vale 0,3 ex -> sai de t1
    let t1 = out.lines().skip_while(|l| !l.contains("$tier->t1 ")).nth(2).unwrap();
    assert!(!t1.contains("\"Ring\""), "{t1}");
    // as linhas não relacionadas permanecem idênticas
    for l in src.lines().filter(|l| l.contains("SetFontSize") || l.contains("PlayEffect")) {
        assert!(out.contains(l));
    }
    // idempotência de contagem: gerar de novo sobre a saída não muda blocos
    let (out2, _, _, _) = generate_text(&src, &cache, &FilterOptions { build_bases: vec![], build_uniques: vec![], min_exalted_show: 0.0, ..opts() });
    assert_eq!(FilterFile::parse(&out2).block_count(), before.block_count());
}

/// Usa o NeverSink real se já estiver no cache local (não baixa nada).
#[test]
fn real_neversink_if_cached() {
    let dir = exc_core::filter::neversink_dir();
    let Some(file) = std::fs::read_dir(&dir).ok().and_then(|d| {
        d.flatten().find_map(|e| {
            let p = e.path().join("s2.filter");
            p.exists().then_some(p)
        })
    }) else {
        eprintln!("sem cache do NeverSink; pulando");
        return;
    };
    let src = std::fs::read_to_string(file).unwrap();
    let cache = PriceCache::load(&fx("prices.json")).unwrap();
    let before = FilterFile::parse(&src);
    check_syntax(&before);
    assert_eq!(before.to_text(), src, "round-trip literal");
    let (out, _, _, _) = generate_text(&src, &cache, &opts());
    let after = FilterFile::parse(&out);
    check_syntax(&after);
    assert_eq!(after.hide_count(), before.hide_count());
    assert_eq!(after.show_count(), before.show_count() + 3);
}

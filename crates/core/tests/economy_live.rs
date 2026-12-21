//! Teste de rede (poe.ninja). Rode com: cargo test -p exc-core --release --test economy_live -- --ignored --nocapture
use exc_core::economy::PriceCache;
use std::time::Instant;

#[test]
#[ignore]
fn live_sync_save_load() {
    let t = Instant::now();
    let (cache, rep) = PriceCache::sync(None).unwrap();
    println!("sync {:?}: league={} entries={} ok={} failed={:?}", t.elapsed(), rep.league, rep.entries, rep.ok.len(), rep.failed);
    let path = std::env::temp_dir().join("exc-live-prices.json");
    cache.save(&path).unwrap();
    println!("size {} bytes", std::fs::metadata(&path).unwrap().len());
    let t = Instant::now();
    let l = PriceCache::load(&path).unwrap();
    println!("load {:?}", t.elapsed());
    let t = Instant::now();
    let mut hits = 0;
    for _ in 0..100_000 {
        hits += l.lookup("Divine Orb").is_some() as u32;
    }
    println!("lookup avg {:?}", t.elapsed() / 100_000);
    assert!(hits > 0 && rep.failed.is_empty());
    let _ = std::fs::remove_file(path);
}

//! Teste com rede: `cargo test --release -p exc-core --test names_live -- --ignored --nocapture`
use exc_core::names::{default_names_path, NameMap};
use std::time::Instant;

#[test]
#[ignore = "usa a rede"]
fn live_build_save_load() {
    let t = Instant::now();
    let m = NameMap::build("pt").unwrap();
    println!("build: {:?}, entries {}, collisions {}", t.elapsed(), m.len(), m.collisions);
    let path = std::env::temp_dir().join("exc-names-live").join("names_pt.json");
    m.save(&path).unwrap();
    println!("size: {} bytes (default path {})", std::fs::metadata(&path).unwrap().len(), default_names_path("pt").display());
    let t = Instant::now();
    let l = NameMap::load(&path).unwrap();
    println!("load: {:?}", t.elapsed());
    for k in ["Orbe Exaltado", "Orbe Divino", "Coroa de Espinhos", "Coroa de Galhos", "Faca de Esfolar", "Gema de Habilidade Bruta (Nível 14)", "Gema de Espírito Bruta", "Orbe do Caos", "Pergaminho de Sabedoria", "Clamor Ancestral"] {
        println!("{k:45} -> {:?}", l.to_en(k));
    }
    let t = Instant::now();
    let mut n = 0;
    for _ in 0..100_000 { n += l.to_en("Orbe Exaltado").is_some() as u32; }
    println!("lookup: {:?}/op ({n})", t.elapsed() / 100_000);
    assert_eq!(l.to_en("Orbe Exaltado"), Some("Exalted Orb"));
}

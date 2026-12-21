//! Teste de ponta a ponta do motor; só roda se o PoB estiver instalado (`exc build setup`).

use exc_pob::{Pob, install};

#[test]
fn novo_build_calcula_e_aloca() {
    let Some(dir) = install::installed_dir() else {
        eprintln!("PoB não instalado: teste ignorado");
        return;
    };
    let pob = Pob::open(&dir).unwrap();
    pob.new_build("Witch", "Infernalist", 90).unwrap();
    let base = pob.stats().unwrap();
    assert!(base["Life"] > 500.0);
    pob.add_skill(&["Fireball".into()], None).unwrap();
    let with_skill = pob.stats().unwrap();
    assert!(with_skill["CombinedDPS"] > base["CombinedDPS"]);
    let hits = pob.tree_search("chaos inoculation", 3).unwrap();
    assert_eq!(hits[0].name, "Chaos Inoculation");
    let added = pob.allocate_nodes(&[hits[0].id]).unwrap();
    assert!(added >= 1);
    assert!(pob.stats().unwrap()["Life"] < 10.0, "CI deixa a vida em 1");
    // exportar e reimportar dá os mesmos números
    let before = pob.stats().unwrap();
    let code = pob.export_code().unwrap();
    pob.new_build("Ranger", "", 1).unwrap();
    pob.load_build_code(&code).unwrap();
    let after = pob.stats().unwrap();
    assert_eq!(after["Life"], before["Life"]);
    assert!((after["CombinedDPS"] - before["CombinedDPS"]).abs() < 1e-6);
    assert_eq!(pob.info().unwrap().class, "Witch");
}

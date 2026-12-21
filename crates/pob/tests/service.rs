//! Serviço usado pelo daemon: cache de builds por hash e whatif sem alterar a base. Só roda com o PoB instalado.

use exc_pob::install;
use exc_pob::service::{Req, Service, WhatifReq, hash_text};
use exc_pob::Snap;

fn snaps(s: &mut Service, builds: &[&str]) -> Vec<Snap> {
    let v = s.handle(&Req::Snap { builds: builds.iter().map(|b| b.to_string()).collect() }).unwrap();
    serde_json::from_value(v).unwrap()
}

#[test]
fn cache_alterna_builds_e_whatif_nao_muda_a_base() {
    let Some(dir) = install::installed_dir() else {
        eprintln!("PoB não instalado: teste ignorado");
        return;
    };
    let mut s = Service::open(&dir).unwrap();
    let (a, b) = ("new:Witch/Infernalist@90", "new:Ranger@60");
    let first = snaps(&mut s, &[a, b]);
    assert_eq!(first[0].info.class, "Witch");
    assert_eq!(first[1].info.class, "Ranger");
    // A volta da reserva com os mesmos números, e B também.
    let again = snaps(&mut s, &[a, b, a]);
    assert_eq!(again[0].raw, first[0].raw);
    assert_eq!(again[1].raw, first[1].raw);
    assert_eq!(again[2].raw, first[0].raw);

    let w = WhatifReq { build: a.into(), gems: Some(vec!["Fireball".into()]), ..Default::default() };
    let v = s.handle(&Req::Whatif(w.clone())).unwrap();
    let before: Snap = serde_json::from_value(v["before"].clone()).unwrap();
    let after: Snap = serde_json::from_value(v["after"].clone()).unwrap();
    assert_eq!(before.raw, first[0].raw);
    assert!(after.raw["CombinedDPS"] > before.raw["CombinedDPS"]);
    // A base continua intacta depois do whatif (antes e depois de `refresh`), e repetir dá o mesmo resultado.
    s.refresh();
    assert_eq!(snaps(&mut s, &[a])[0].raw, first[0].raw);
    let v2 = s.handle(&Req::Whatif(w)).unwrap();
    assert_eq!(serde_json::from_value::<Snap>(v2["after"].clone()).unwrap().raw, after.raw);
    // Sem `refresh`: o pedido seguinte recarrega sozinho.
    assert_eq!(snaps(&mut s, &[a])[0].raw, first[0].raw);
    // Erro no meio do whatif não deixa a base suja.
    let bad = WhatifReq { build: a.into(), add_node: vec![u32::MAX], ..Default::default() };
    assert!(s.handle(&Req::Whatif(bad)).is_err());
    assert_eq!(snaps(&mut s, &[a])[0].raw, first[0].raw);
}

#[test]
fn hash_ignora_espacos_nas_pontas() {
    assert_eq!(hash_text(" abc\n"), hash_text("abc"));
    assert_ne!(hash_text("abc"), hash_text("abd"));
}

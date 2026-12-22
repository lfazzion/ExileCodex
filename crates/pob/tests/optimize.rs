//! Objetivos, atributos e o protocolo do lote; só roda se o PoB estiver instalado (`exc build setup`).

use exc_pob::optimize::{Objective, OptParams, Record, Work, handle_work, optimize};
use exc_pob::{Pob, install};

/// Um teste só: cada `Pob` carrega todos os dados do jogo.
#[test]
fn objetivos_e_lote() {
    let Some(dir) = install::installed_dir() else {
        eprintln!("PoB não instalado: teste ignorado");
        return;
    };
    let pob = Pob::open(&dir).unwrap();

    // Listas e triagem, como o processo principal pede ao trabalhador.
    let list = handle_work(&pob, &Work::List);
    let asc = list["ascendancies"].as_array().unwrap();
    assert!(asc.iter().any(|a| a[0] == "Witch" && a[1] == "Infernalist"), "{asc:?}");
    let skills = list["skills"].as_array().unwrap();
    assert!(skills.iter().any(|s| s == "Fireball"));
    assert!(!skills.iter().any(|s| s == "Controlled Destruction"), "suporte na lista de habilidades");
    let probe = |skill: &str| handle_work(&pob, &Work::Probe { skill: skill.into(), level: 90 })["dps"].as_f64().unwrap();
    assert!(probe("Fireball") > 0.0);

    let params = |objective| OptParams {
        class: "Witch".into(),
        ascend: "Infernalist".into(),
        skill: "Fireball".into(),
        objective,
        max_supports: 2,
        beam: 1,
        max_evals: 300,
        swaps: 1,
        ..OptParams::default()
    };
    for objective in [Objective::Forca, Objective::Clear, Objective::Ambos] {
        let r = optimize(&pob, &params(objective), &mut |_| {}).unwrap();
        assert!(r.value > 0.0, "{objective:?}");
        assert!(r.reqs_ok, "{objective:?}: requisitos não atendidos");
        assert!(r.points <= r.points_budget && r.asc_points <= exc_pob::optimize::ASC_POINTS);
        assert_eq!(r.attribute_nodes.iter().sum::<u32>() as usize > 0, r.points > 0);
        // Todo passo da árvore corresponde a um alvo, em ordem.
        assert!(r.tree.iter().enumerate().all(|(i, s)| s.step == i + 1));
        // O código exportado reproduz o DPS do benchmark.
        pob.load_build_code(&r.code).unwrap();
        let s = pob.stats().unwrap();
        let dps = s["TotalDPS"].max(s["CombinedDPS"]);
        assert!((dps - r.end.dps).abs() <= 1e-6 * r.end.dps, "{dps} != {}", r.end.dps);
    }

    // O registro do lote é o mesmo resultado, e não depende do que o trabalhador calculou antes.
    let p = params(Objective::Dps);
    let v = handle_work(&pob, &Work::Opt { key: p.key("t"), params: Box::new(p.clone()) });
    let rec: Record = serde_json::from_value(v).unwrap();
    assert_eq!(rec.status, "ok", "{:?}", rec.error);
    assert_eq!(rec.code, optimize(&pob, &p, &mut |_| {}).unwrap().code);

    // Suportes com condição de uso inflariam o DPS: ficam fora dos candidatos.
    pob.load_build_code(&rec.code).unwrap();
    let cands = pob.opt_support_candidates().unwrap();
    assert!(!cands.iter().any(|c| c == "Hit and Run" || c == "Cadence"), "{cands:?}");

    // Nível baixo: a gema fica no nível que o personagem pode usar, não no 20.
    pob.new_build("Witch", "Infernalist", 32).unwrap();
    pob.add_skill(&["Fireball".to_string()], None).unwrap();
    let xml = pob.export_xml().unwrap();
    let gem = xml.lines().find(|l| l.contains("nameSpec=\"Fireball\"")).unwrap();
    assert!(gem.contains(" level=\"9\""), "{gem}");

    // Restrição impossível: o resultado sai marcado.
    let r = optimize(&pob, &OptParams { ehp_min: 1e12, ..p }, &mut |_| {}).unwrap();
    assert!(!r.meets);
}

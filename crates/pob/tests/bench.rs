//! Benchmark determinístico: mesma saída em duas execuções, configuração do jogador descartada.
//! Só roda com o PoB instalado.

use exc_pob::bench::{self, BenchBuild, RawBench};
use exc_pob::install;
use exc_pob::service::{Req, Service};

fn bench_raw(s: &mut Service, build: &str) -> RawBench {
    let v = s.handle(&Req::Bench { build: build.into(), profiles: vec!["pinnacle".into(), "mapping".into()] }).unwrap();
    serde_json::from_value(v).unwrap()
}

/// XML de uma build Witch/Infernalist 90, com ou sem Fireball.
fn xml(s: &Service, skill: bool) -> String {
    let pob = s.pob();
    pob.new_build("Witch", "Infernalist", 90).unwrap();
    if skill {
        pob.add_skill(&["Fireball".to_string()], None).unwrap();
    }
    pob.export_xml().unwrap()
}

#[test]
fn bench_deterministico_e_config_do_jogador_descartada() {
    let Some(dir) = install::installed_dir() else {
        eprintln!("PoB não instalado: teste ignorado");
        return;
    };
    let mut s = Service::open(&dir).unwrap();
    let plain = xml(&s, true);
    let empty = xml(&s, false);
    // Mesma build com configuração "inflada" pelo jogador: inimigo chocado, vida cheia, cargas e mods livres.
    let inflated = plain
        .replace(
            "<ConfigSet id=\"1\">",
            "<ConfigSet id=\"1\">\n<Input name=\"conditionEnemyShocked\" boolean=\"true\"/>\n<Input name=\"conditionFullLife\" boolean=\"true\"/>\n\
             <Input name=\"useFrenzyCharges\" boolean=\"true\"/>\n<Input name=\"enemyIsBoss\" string=\"None\"/>\n<Input name=\"conditionShockEffect\" number=\"50\"/>",
        )
        .replace("<CustomModifierBlock enabled=\"true\" title=\"Default\">", "<CustomModifierBlock enabled=\"true\" title=\"Default\">\n100% more Damage\n+500 to maximum Life");
    assert_ne!(plain, inflated, "o XML de teste não foi alterado");

    // A própria PoB mostra a diferença (sanidade do teste): a build inflada calcula bem mais.
    let raw_plain_calc = s.handle(&Req::Snap { builds: vec![plain.clone()] }).unwrap();
    let raw_infl_calc = s.handle(&Req::Snap { builds: vec![inflated.clone()] }).unwrap();
    let dps = |v: &serde_json::Value| v[0]["raw"]["CombinedDPS"].as_f64().unwrap();
    assert!(dps(&raw_infl_calc) > dps(&raw_plain_calc) * 2.0);

    let a1 = bench_raw(&mut s, &plain);
    let a2 = bench_raw(&mut s, &plain);
    assert_eq!(serde_json::to_string(&a1).unwrap(), serde_json::to_string(&a2).unwrap(), "duas execuções divergiram");
    assert!(a1.overrides.is_empty(), "build limpa não deve ter config descartada: {:?}", a1.overrides);

    // Inflada: mesma saída que a limpa (a config do jogador é descartada), e a lista do que foi descartado aparece.
    let inf = bench_raw(&mut s, &inflated);
    assert_eq!(inf.profiles, a1.profiles, "a configuração do jogador vazou para o benchmark");
    for k in ["conditionEnemyShocked=true", "conditionFullLife=true", "useFrenzyCharges=true", "enemyIsBoss=None"] {
        assert!(inf.overrides.iter().any(|o| o == k), "faltou {k} em {:?}", inf.overrides);
    }
    assert!(inf.overrides.iter().any(|o| o.starts_with("modificadores_personalizados=")));

    // Pinnacle é mais duro que raro de mapa para o mesmo ataque; os dois perfis vieram.
    let (p, m) = (&a1.profiles["pinnacle"], &a1.profiles["mapping"]);
    assert!(p["CombinedDPS"] < m["CombinedDPS"]);
    // Sem skill: DPS bem menor.
    let e = bench_raw(&mut s, &empty);
    assert!(e.profiles["pinnacle"]["CombinedDPS"] < p["CombinedDPS"] / 10.0);
}

#[test]
fn ranking_pontua_e_ordena() {
    let Some(dir) = install::installed_dir() else {
        eprintln!("PoB não instalado: teste ignorado");
        return;
    };
    let mut s = Service::open(&dir).unwrap();
    let (a, b) = (xml(&s, true), xml(&s, false));
    let mut v = vec![BenchBuild::from_raw("sem-skill", bench_raw(&mut s, &b)), BenchBuild::from_raw("fireball", bench_raw(&mut s, &a))];
    assert_eq!(bench::rank(&mut v), "referencia");
    assert_eq!(v[0].label, "fireball");
    assert_eq!(v[0].rank, 1);
    assert!(v[0].score.value > v[1].score.value);
    // Com 5 ou mais, percentil: o melhor fica perto de 100.
    let mut many: Vec<BenchBuild> = (0..4).map(|i| BenchBuild::from_raw(&format!("vazia{i}"), bench_raw(&mut s, &b))).collect();
    many.push(BenchBuild::from_raw("fireball", bench_raw(&mut s, &a)));
    assert_eq!(bench::rank(&mut many), "percentil");
    assert_eq!(many[0].label, "fireball");
    assert!(many[0].score.dps_pct > 85.0);
}

#[test]
fn perfis_documentados() {
    let p = bench::profiles_for("both").unwrap();
    assert_eq!(p.iter().map(|x| x.name).collect::<Vec<_>>(), ["pinnacle", "mapping"]);
    assert!(p[0].describe().contains("enemyIsBoss=Pinnacle") && p[0].describe().contains("enemyLevel=82"));
    assert!(p[1].describe().contains("enemyIsBoss=None") && p[1].describe().contains("enemyLevel=79"));
    assert!(bench::profiles_for("xyz").is_err());
}

#[test]
fn otimizador_deterministico() {
    let Some(dir) = install::installed_dir() else {
        eprintln!("PoB não instalado: teste ignorado");
        return;
    };
    let s = Service::open(&dir).unwrap();
    let p = exc_pob::optimize::OptParams {
        class: "Witch".into(),
        ascend: "Infernalist".into(),
        level: 90,
        skill: "Fireball".into(),
        max_supports: 2,
        beam: 2,
        max_evals: 300,
        ..Default::default()
    };
    let a = exc_pob::optimize::optimize(s.pob(), &p, &mut |_| {}).unwrap();
    let b = exc_pob::optimize::optimize(s.pob(), &p, &mut |_| {}).unwrap();
    assert_eq!(a.code, b.code, "duas execuções divergiram");
    assert_eq!(a.supports.len(), 2);
    assert!(a.end.dps > a.after_supports.dps && a.after_supports.dps > a.start.dps);
    assert!(a.bench.clear.as_ref().is_some_and(|c| c.value > 0.0));
}

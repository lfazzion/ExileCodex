//! Renderiza um item (en ou pt-BR) como texto de item em inglês, no formato aceito pelo
//! Path of Building. Os mods são traduzidos pelo `data/stats` do trade: texto pt -> id do stat
//! -> modelo em inglês do mesmo id, com os números rolados.

use crate::item::{Item, Lang, ModKind, Rarity};
use crate::names::NameMap;
use crate::trade::{normalize, StatDb};
use anyhow::{bail, Result};

/// Pares de palavras para inverter o lado do modelo quando o texto original era "reduzido".
const FLIP: &[(&str, &str)] = &[("increased", "reduced"), ("more", "less"), ("faster", "slower")];

/// Sufixos de texto que o trade não tem no modelo.
const NOTES: &[&str] = &[" — Valor não escalável", " — Unscalable Value"];

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Preenche os `#` do modelo. `None` se faltarem números.
fn fill(template: &str, nums: &[f64], plus: bool, negated: bool) -> Option<String> {
    let mut tpl = template.to_string();
    let mut nums: Vec<f64> = nums.to_vec();
    if negated {
        let words: Vec<&str> = tpl.split(' ').collect();
        let flipped = FLIP.iter().find(|(a, _)| words.contains(a));
        match flipped {
            Some((a, b)) => {
                tpl = words.iter().map(|w| if w == a { *b } else { *w }).collect::<Vec<_>>().join(" ");
                for n in nums.iter_mut() {
                    *n = n.abs();
                }
            }
            None => {
                for n in nums.iter_mut() {
                    *n = -n.abs();
                }
            }
        }
    }
    let holes = tpl.matches('#').count();
    if holes == 0 {
        return Some(tpl);
    }
    if nums.len() < holes {
        return None;
    }
    // "# to ..." / "#% to ...": o jogo imprime com sinal.
    let lead_plus = holes == 1 && (plus || tpl.starts_with("# to ") || tpl.starts_with("#% to "));
    let mut out = String::with_capacity(tpl.len() + 8);
    let mut k = 0;
    for (i, ch) in tpl.char_indices() {
        if ch == '#' {
            let v = nums[k];
            if i == 0 && lead_plus && v >= 0.0 {
                out.push('+');
            }
            out.push_str(&fmt_num(v));
            k += 1;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

/// Tradução de uma linha de mod. `Err(())` quando não há stat equivalente.
fn translate_line(text: &str, kind: ModKind, stats_src: &StatDb, stats_en: &StatDb) -> Result<String, ()> {
    let mut text = text.trim();
    for n in NOTES {
        if let Some(t) = text.strip_suffix(n) {
            text = t;
        }
    }
    let m = stats_src.find(text, kind).ok_or(())?;
    let tpl = stats_en.template(&m.id).ok_or(())?;
    let nums = normalize(text, false, stats_src.lang == "pt").nums;
    fill(tpl, &nums, text.starts_with('+'), m.negated).ok_or(())
}

/// Base em inglês. Em itens mágicos o nome impresso é "Base afixos", então tenta janelas de
/// palavras, da maior para a menor, quando o nome inteiro não é conhecido.
fn english_base(name: &str, names: &NameMap) -> String {
    if let Some(en) = names.to_en(name) {
        return en.to_string();
    }
    let words: Vec<&str> = name.split_whitespace().collect();
    for len in (1..words.len()).rev() {
        for start in 0..=words.len() - len {
            let cand = words[start..start + len].join(" ");
            if let Some(en) = names.to_en(&cand) {
                return en.to_string();
            }
        }
    }
    name.to_string()
}

fn tag(kind: ModKind) -> &'static str {
    match kind {
        ModKind::Rune => "{rune}",
        ModKind::Enchant => "{enchant}",
        ModKind::Crafted => "{crafted}",
        ModKind::Fractured => "{fractured}",
        ModKind::Desecrated => "{desecrated}",
        _ => "",
    }
}

/// Item como texto do PoB em inglês, mais as linhas de mod sem tradução (omitidas do texto).
pub fn to_pob_text(
    item: &Item,
    names: &NameMap,
    stats_pt: &StatDb,
    stats_en: &StatDb,
) -> Result<(String, Vec<String>)> {
    let src = if item.lang == Lang::En { stats_en } else { stats_pt };
    if stats_en.template("explicit.stat_0").is_none() && stats_en.template("stat_3299347043").is_none() {
        bail!("cache de stats em inglês sem textos; apague trade_stats_en.json para baixar de novo");
    }
    let pt = item.lang != Lang::En;
    let tr = |s: &str| -> String {
        if pt { names.to_en(s).map(str::to_string).unwrap_or_else(|| s.to_string()) } else { s.to_string() }
    };
    let rarity = match item.rarity {
        Rarity::Normal => "NORMAL",
        Rarity::Magic => "MAGIC",
        Rarity::Rare => "RARE",
        Rarity::Unique => "UNIQUE",
        _ => bail!("raridade sem texto de PoB"),
    };
    let mut out = format!("Rarity: {rarity}\n");
    match item.rarity {
        Rarity::Rare => {
            out.push_str(item.name.unwrap_or(item.base_type));
            out.push('\n');
            out.push_str(&if pt { english_base(item.base_type, names) } else { item.base_type.to_string() });
            out.push('\n');
        }
        Rarity::Unique => {
            out.push_str(&item.name.map(tr).unwrap_or_else(|| tr(item.base_type)));
            out.push('\n');
            out.push_str(&if pt { english_base(item.base_type, names) } else { item.base_type.to_string() });
            out.push('\n');
        }
        _ => {
            let base = if pt { english_base(item.base_type, names) } else { item.base_type.to_string() };
            out.push_str(&base);
            out.push('\n');
        }
    }
    if let Some(l) = item.item_level {
        out.push_str(&format!("Item Level: {l}\n"));
    }
    if let Some(q) = item.quality {
        out.push_str(&format!("Quality: +{q}%\n"));
    }

    let mut missing = Vec::new();
    let mut implicit: Vec<String> = Vec::new();
    let mut explicit: Vec<String> = Vec::new();
    for pass in [true, false] {
        for m in &item.mods {
            let head = matches!(m.kind, ModKind::Implicit | ModKind::Enchant | ModKind::Rune);
            if head != pass {
                continue;
            }
            match translate_line(m.text, m.kind, src, stats_en) {
                Ok(line) => {
                    let line = format!("{}{}", tag(m.kind), line);
                    if head { implicit.push(line) } else { explicit.push(line) }
                }
                Err(()) => missing.push(m.text.to_string()),
            }
        }
    }
    out.push_str(&format!("Implicits: {}\n", implicit.len()));
    for l in implicit.iter().chain(explicit.iter()) {
        out.push_str(l);
        out.push('\n');
    }
    Ok((out, missing))
}

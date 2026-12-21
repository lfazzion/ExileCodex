//! Parte pura do overlay: item copiado + cache -> linhas do popup.
//! Sem Win32 aqui, para ser testável. Espelha o fluxo de `exc price` (crates/cli).

use anyhow::Result;
use exc_core::economy::PriceCache;
use exc_core::item::{self, Lang, Rarity};
use exc_core::names::NameMap;

/// Cache mais velho que isto é sinalizado como desatualizado.
pub const STALE_SECS: u64 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Title,
    Sub,
    Value,
    Dim,
    Warn,
}

impl Style {
    pub fn as_u8(self) -> u8 {
        match self {
            Style::Title => 0,
            Style::Sub => 1,
            Style::Value => 2,
            Style::Dim => 3,
            Style::Warn => 4,
        }
    }

    pub fn from_u8(n: u8) -> Style {
        match n {
            0 => Style::Title,
            1 => Style::Sub,
            2 => Style::Value,
            4 => Style::Warn,
            _ => Style::Dim,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub style: Style,
}

fn line(style: Style, text: impl Into<String>) -> Line {
    Line { text: text.into(), style }
}

pub struct Reply {
    pub lines: Vec<Line>,
    /// Raro sem preço no poe.ninja: o chamador deve consultar o trade2 numa thread
    /// e acrescentar o resultado (a última linha de `lines` é o marcador "consultando").
    pub wants_trade: bool,
}

/// Número com vírgula decimal (pt-BR) e casas conforme a grandeza.
pub fn fmt_num(v: f64, unit: &str) -> String {
    let v = (v * 1000.0).round() / 1000.0; // 0,9999 vira 1,00, não "1,000"
    let dec = if v >= 100.0 {
        0
    } else if v >= 10.0 {
        1
    } else if v >= 1.0 {
        2
    } else {
        3
    };
    format!("{v:.dec$} {unit}").replace('.', ",")
}

fn fmt_age(secs: u64) -> String {
    if secs < 90 {
        "agora há pouco".into()
    } else if secs < 5400 {
        format!("há {} min", (secs + 30) / 60)
    } else {
        format!("há {} h", (secs + 1800) / 3600)
    }
}

/// Linha de idade do cache; `Warn` quando passou de `STALE_SECS`.
fn age_line(cache: &PriceCache, now: u64) -> Line {
    let age = now.saturating_sub(cache.fetched_at);
    if age > STALE_SECS {
        line(Style::Warn, format!("preços {} (desatualizado)", fmt_age(age)))
    } else {
        line(Style::Dim, format!("preços {}", fmt_age(age)))
    }
}

/// Avalia o texto copiado do jogo. `Err` = o texto não é um item (o chamador tenta outro atalho de cópia).
pub fn evaluate(text: &str, cache: Option<&PriceCache>, names: Option<&NameMap>, now: u64) -> Result<Reply> {
    let it = item::parse(text)?;
    let Some(cache) = cache else {
        return Ok(Reply {
            lines: vec![
                line(Style::Title, it.name.unwrap_or(it.base_type).to_string()),
                line(Style::Warn, "sem cache de preços ainda (baixando em segundo plano)"),
            ],
            wants_trade: false,
        });
    };
    // Cliente pt-BR: traduz para o inglês do poe.ninja (igual a `exc price`).
    let names = if it.lang == Lang::PtBr { names } else { None };
    let tr = |s: &str| -> String { names.and_then(|m| m.to_en(s)).unwrap_or(s).to_string() };
    let lvl_word = if names.is_some() { "Nível" } else { "Level" };

    let shown = it.name.unwrap_or(it.base_type).to_string();
    let name = tr(it.price_name());
    let hit = match (it.rarity, it.name) {
        (Rarity::Unique, Some(n)) => {
            let n = tr(n);
            cache.lookup_variant(&n, &tr(it.base_type)).or_else(|| cache.lookup(&n))
        }
        _ => cache.lookup(&name).or_else(|| {
            it.gem_level
                .and_then(|lv| cache.lookup(&tr(&format!("{} ({lvl_word} {lv})", it.price_name()))))
        }),
    };
    let qty = it.stack_size.map(|(n, _)| n).unwrap_or(1) as f64;

    let mut lines = Vec::with_capacity(5);
    if let Some(p) = hit {
        let div = p.value * qty;
        let ex = cache.to_exalted(div);
        let title = if qty > 1.0 { format!("{shown}  x{qty}") } else { shown.clone() };
        lines.push(line(Style::Title, title));
        // Nome em inglês só quando difere do que aparece no jogo.
        if p.name.eq_ignore_ascii_case(&shown) {
            lines.push(line(Style::Sub, p.category.clone()));
        } else {
            lines.push(line(Style::Sub, format!("{} \u{b7} {}", p.name, p.category)));
        }
        lines.push(line(Style::Value, format!("{}  \u{b7}  {}", fmt_num(ex, "ex"), fmt_num(div, "div"))));
        if qty > 1.0 {
            lines.push(line(Style::Dim, format!("unidade: {}", fmt_num(cache.to_exalted(p.value), "ex"))));
        }
        lines.push(age_line(cache, now));
        return Ok(Reply { lines, wants_trade: false });
    }

    lines.push(line(Style::Title, shown));
    if it.name.is_some() && it.base_type != lines[0].text {
        lines.push(line(Style::Sub, it.base_type.to_string()));
    }
    // Raros, e mágicos/bases de categoria conhecida, vão para o trade2.
    let wants_trade = match it.rarity {
        Rarity::Rare => true,
        Rarity::Magic | Rarity::Normal => exc_core::trade::category_for(it.item_class).is_some(),
        _ => false,
    };
    match it.rarity {
        _ if wants_trade => lines.push(line(Style::Dim, "consultando trade\u{2026}")),
        Rarity::Magic | Rarity::Normal => lines.push(line(Style::Warn, "sem preço (mágico/base)")),
        Rarity::Gem => lines.push(line(Style::Warn, "gema lapidada: sem preço (só as brutas)")),
        _ => lines.push(line(Style::Warn, "não encontrado no cache")),
    }
    if !wants_trade {
        lines.push(age_line(cache, now));
    }
    Ok(Reply { lines, wants_trade })
}

#[cfg(test)]
mod tests {
    use super::*;
    use exc_core::economy::PriceCache;

    fn fixture(name: &str) -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/items").join(name);
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    /// Cache sintético via a mesma ingestão do poe.ninja (formatos verificados em docs/HISTORICO.md).
    fn cache() -> PriceCache {
        let mut c = PriceCache::default();
        c.league = "Teste".into();
        c.fetched_at = 1_000_000;
        let ex = br#"{"core":{"rates":{"exalted":200,"chaos":100}},
            "items":[{"id":"exalted","name":"Exalted Orb"}],
            "lines":[{"id":"exalted","primaryValue":0.005,"volumePrimaryValue":100}]}"#;
        assert_eq!(c.ingest_exchange("Currency", ex).unwrap(), 1);
        let st = br#"{"lines":[{"name":"Crown of Thorns","baseType":"Thicket Crown","primaryValue":0.004,"listingCount":9}]}"#;
        assert_eq!(c.ingest_stash("UniqueArmours", st).unwrap(), 1);
        c
    }

    fn names() -> NameMap {
        NameMap::from_sources(
            "pt",
            "{\"name\":\"Orbe Exaltado\",\"refName\":\"Exalted Orb\",\"namespace\":\"ITEM\"}\n{\"name\":\"Coroa de Espinhos\",\"refName\":\"Crown of Thorns\",\"namespace\":\"UNIQUE\"}\n",
            None,
            None,
        )
        .unwrap()
    }

    #[test]
    fn fmt() {
        assert_eq!(fmt_num(0.8, "ex"), "0,800 ex");
        assert_eq!(fmt_num(4.0, "ex"), "4,00 ex");
        assert_eq!(fmt_num(123.4, "div"), "123 div");
        assert_eq!(fmt_age(30), "agora há pouco");
        assert_eq!(fmt_age(600), "há 10 min");
        assert_eq!(fmt_age(7200), "há 2 h");
    }

    #[test]
    fn currency_stack() {
        let c = cache();
        let n = names();
        let r = evaluate(&fixture("real_ptbr_currency.txt"), Some(&c), Some(&n), 1_000_100).unwrap();
        assert!(!r.wants_trade);
        assert_eq!(r.lines[0].text, "Orbe Exaltado  x4");
        assert_eq!(r.lines[1].text, "Exalted Orb \u{b7} Currency");
        assert_eq!(r.lines[2].text, "4,00 ex  \u{b7}  0,020 div");
        assert_eq!(r.lines[3].text, "unidade: 1,00 ex");
    }

    #[test]
    fn unique_translated() {
        let c = cache();
        let n = names();
        let r = evaluate(&fixture("real_ptbr_unique_helmet.txt"), Some(&c), Some(&n), 1_000_100).unwrap();
        assert_eq!(r.lines[0].text, "Coroa de Espinhos");
        assert!(r.lines[1].text.starts_with("Crown of Thorns"), "{:?}", r.lines);
        assert!(r.lines[2].text.starts_with("0,800 ex"), "{:?}", r.lines);
    }

    #[test]
    fn rare_wants_trade() {
        let c = cache();
        let r = evaluate(&fixture("real_ptbr_rare_dagger.txt"), Some(&c), None, 1_000_100).unwrap();
        assert!(r.wants_trade);
        assert_eq!(r.lines[0].text, "Bisturi Temporal");
        assert!(r.lines.last().unwrap().text.starts_with("consultando"));
    }

    #[test]
    fn magic_goes_to_trade_gem_does_not() {
        let c = cache();
        for f in ["real_ptbr_magic_flask.txt", "real_ptbr_magic_charm.txt"] {
            let r = evaluate(&fixture(f), Some(&c), None, 1_000_100).unwrap();
            assert!(r.wants_trade, "{f}");
            assert!(r.lines.last().unwrap().text.starts_with("consultando"), "{f}");
        }
        let r = evaluate(&fixture("real_ptbr_gem.txt"), Some(&c), None, 1_000_100).unwrap();
        assert!(!r.wants_trade);
        assert!(r.lines.iter().any(|l| l.style == Style::Warn && l.text.contains("gema")), "{:?}", r.lines);
    }

    #[test]
    fn no_cache_and_stale() {
        let r = evaluate(&fixture("real_ptbr_currency.txt"), None, None, 0).unwrap();
        assert!(r.lines.iter().any(|l| l.style == Style::Warn));
        let c = cache();
        let r = evaluate(&fixture("real_ptbr_gem.txt"), Some(&c), None, 1_000_000 + 7300).unwrap();
        assert!(r.lines.iter().any(|l| l.text.contains("desatualizado")), "{:?}", r.lines);
    }

    #[test]
    fn garbage_is_error() {
        assert!(evaluate("isto não é um item", None, None, 0).is_err());
    }
}

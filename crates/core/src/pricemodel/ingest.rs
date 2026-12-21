//! Lê o JSON bruto de um anúncio do trade2 (`result[i]` do /fetch) e extrai o que o modelo usa:
//! base, ilvl, corrompido, mods (id de stat + valor + tier) e preço. Sem rede, sem estado.

use serde_json::Value;

use crate::trade::category_for;

/// Anúncio já interpretado, ainda com textos (a internação em ids é feita pelo armazém).
#[derive(Debug, Clone)]
pub struct Parsed {
    /// Hash de 64 bits do id do anúncio (deduplicação).
    pub id: u64,
    pub class: Option<String>,
    pub base: String,
    pub ilvl: u16,
    pub corrupted: bool,
    /// (id completo `explicit.stat_N`, valor, tier 0 = desconhecido)
    pub stats: Vec<(String, f32, u8)>,
    pub amount: f64,
    pub currency: String,
    /// Hash do nome da conta (0 = desconhecido). Só o hash é guardado.
    pub seller: u32,
    /// Compra instantânea (`listing.fee` presente) ou sussurro.
    pub instant: bool,
    /// Taxa em ouro da compra instantânea.
    pub fee: u32,
    pub afk: bool,
}

pub fn fnv64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub fn fnv32(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16_777_619);
    }
    h
}

/// Classe canônica (categoria do trade, ex.: `accessory.ring`) a partir da dica do chamador:
/// aceita a própria categoria ou o nome da classe do item (en/pt).
pub fn normalize_class(hint: Option<&str>) -> Option<String> {
    let h = hint?.trim();
    if h.is_empty() {
        return None;
    }
    if h.contains('.') || h.eq_ignore_ascii_case("jewel") {
        return Some(h.to_ascii_lowercase());
    }
    category_for(h).map(str::to_string)
}

/// `[Resistances|Fire Resistance]` -> `Fire Resistance`; `[Attack]` -> `Attack`.
fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '[' {
            out.push(c);
            continue;
        }
        let mut inner = String::new();
        for d in it.by_ref() {
            if d == ']' {
                break;
            }
            inner.push(d);
        }
        out.push_str(inner.rsplit('|').next().unwrap_or(""));
    }
    out
}

/// Valor da linha de mod: média dos números (faixa "11 to 14" vira 12,5), com sinal.
/// "reduced"/"less"/"slower" invertem o sinal (o trade só tem o lado "increased").
/// Sem número (ex.: "Cannot be Frozen"): 1.
pub fn parse_value(desc: &str) -> f32 {
    let text = strip_markup(desc);
    let b = text.as_bytes();
    let (mut sum, mut n) = (0f64, 0u32);
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let neg = i > 0 && b[i - 1] == b'-' && (i < 2 || b[i - 2] == b' ' || b[i - 2] == b'(');
            let mut raw = String::new();
            while i < b.len() {
                if b[i].is_ascii_digit() {
                    raw.push(b[i] as char);
                    i += 1;
                } else if b[i] == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit() && !raw.contains('.') {
                    raw.push('.');
                    i += 1;
                } else if b[i] == b','
                    && i + 3 < b.len()
                    && b[i + 1..i + 4].iter().all(u8::is_ascii_digit)
                    && !raw.contains('.')
                {
                    i += 1;
                } else {
                    break;
                }
            }
            let v: f64 = raw.parse().unwrap_or(0.0);
            sum += if neg { -v } else { v };
            n += 1;
        } else {
            i += 1;
        }
    }
    if n == 0 {
        return 1.0;
    }
    let mut v = sum / n as f64;
    let low = text.to_lowercase();
    if low.split(|c: char| !c.is_alphabetic()).any(|w| matches!(w, "reduced" | "less" | "slower")) {
        v = -v.abs();
    }
    v as f32
}

fn tier_num(s: &str) -> u8 {
    let d: String = s.chars().filter(char::is_ascii_digit).collect();
    d.parse().unwrap_or(0)
}

/// Mods do item: explícitos, fraturados, profanados e criados. Implícitos, runas e
/// encantamentos ficam de fora (o plano de busca também os ignora).
fn parse_mods(item: &Value) -> Vec<(String, f32, u8)> {
    const GROUPS: [(&str, &str); 4] =
        [("explicit", "explicitMods"), ("fractured", "fracturedMods"), ("desecrated", "desecratedMods"), ("crafted", "craftedMods")];
    let ext = item.get("extended");
    let mut out: Vec<(String, f32, u8)> = Vec::new();
    for (kind, field) in GROUPS {
        let Some(lines) = item.get(field).and_then(Value::as_array) else { continue };
        let mut ids: Vec<Vec<String>> = vec![Vec::new(); lines.len()];
        if let Some(h) = ext.and_then(|e| e.get("hashes")).and_then(|h| h.get(kind)).and_then(Value::as_array) {
            for ent in h {
                let (Some(id), Some(idxs)) = (ent.get(0).and_then(Value::as_str), ent.get(1).and_then(Value::as_array)) else {
                    continue;
                };
                for ix in idxs.iter().filter_map(Value::as_u64) {
                    if let Some(slot) = ids.get_mut(ix as usize) {
                        slot.push(id.to_string());
                    }
                }
            }
        }
        for (i, line) in lines.iter().enumerate() {
            let (desc, hash, mut tier) = match line {
                Value::String(s) => (s.as_str(), None, 0u8),
                Value::Object(o) => (
                    o.get("description").and_then(Value::as_str).unwrap_or(""),
                    o.get("hash").and_then(Value::as_str),
                    o.get("mods")
                        .and_then(|m| m.get(0))
                        .and_then(|m| m.get("tier"))
                        .and_then(Value::as_str)
                        .map(tier_num)
                        .unwrap_or(0),
                ),
                _ => continue,
            };
            if tier == 0 {
                tier = ext
                    .and_then(|e| e.get("mods"))
                    .and_then(|m| m.get(kind))
                    .and_then(|m| m.get(i))
                    .and_then(|m| m.get("tier"))
                    .and_then(Value::as_str)
                    .map(tier_num)
                    .unwrap_or(0);
            }
            // O `hash` da própria linha manda: em respostas reais os índices de `extended.hashes`
            // seguem outra ordem que `explicitMods`. Os índices só valem para linhas em texto puro.
            if let Some(h) = hash {
                ids[i] = vec![h.strip_prefix("stat.").unwrap_or(h).to_string()];
            }
            let v = parse_value(desc);
            for id in std::mem::take(&mut ids[i]) {
                match out.iter_mut().find(|(s, _, _)| *s == id) {
                    Some(e) => {
                        e.1 += v;
                        if e.2 == 0 || (tier != 0 && tier < e.2) {
                            e.2 = tier;
                        }
                    }
                    None => out.push((id, v, tier)),
                }
            }
        }
    }
    out
}

/// Interpreta um anúncio (`{"id", "listing": {...}, "item": {...}}`). `None` se não for raro/mágico,
/// não tiver preço ou faltar id.
pub fn parse_listing(raw: &Value, class_hint: Option<&str>) -> Option<Parsed> {
    let item = raw.get("item")?;
    let listing = raw.get("listing")?;
    if !matches!(item.get("rarity").and_then(Value::as_str)?, "Rare" | "Magic") {
        return None;
    }
    let id = raw.get("id").or_else(|| item.get("id")).and_then(Value::as_str)?;
    let price = listing.get("price")?;
    let amount = price.get("amount").and_then(Value::as_f64)?;
    let currency = price.get("currency").and_then(Value::as_str)?.to_string();
    if !(amount > 0.0) || currency.is_empty() {
        return None;
    }
    let base = item
        .get("baseType")
        .or_else(|| item.get("typeLine"))
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    let seller = listing
        .get("account")
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .map(fnv32)
        .unwrap_or(0);
    let fee = listing.get("fee").and_then(Value::as_u64);
    let afk = listing.pointer("/account/online/status").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("afk"));
    Some(Parsed {
        id: fnv64(id),
        class: normalize_class(class_hint),
        base,
        ilvl: item.get("ilvl").and_then(Value::as_u64).unwrap_or(0).min(u16::MAX as u64) as u16,
        corrupted: item.get("corrupted").and_then(Value::as_bool).unwrap_or(false),
        stats: parse_mods(item),
        amount,
        currency,
        seller,
        instant: fee.is_some(),
        fee: fee.unwrap_or(0).min(u32::MAX as u64) as u32,
        afk,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        assert_eq!(parse_value("+83 to maximum Life"), 83.0);
        assert_eq!(parse_value("+25% to [Resistances|Fire Resistance]"), 25.0);
        assert_eq!(parse_value("Adds 11 to 14 [Fire] damage to [Attack|Attacks]"), 12.5);
        assert_eq!(parse_value("[LifeLeech|Leech] 6.04% of [Physical] [Attack] Damage as Life"), 6.04);
        assert_eq!(parse_value("20% reduced Mana Cost"), -20.0);
        assert_eq!(parse_value("-12% to Cold Resistance"), -12.0);
        assert_eq!(parse_value("+1,250 to Armour"), 1250.0);
        assert_eq!(parse_value("Cannot be Frozen"), 1.0);
    }

    #[test]
    fn classes() {
        assert_eq!(normalize_class(Some("accessory.ring")).as_deref(), Some("accessory.ring"));
        assert_eq!(normalize_class(Some("Rings")).as_deref(), Some("accessory.ring"));
        assert_eq!(normalize_class(Some("Anéis")).as_deref(), Some("accessory.ring"));
        assert_eq!(normalize_class(Some("???")), None);
        assert_eq!(normalize_class(None), None);
    }
}

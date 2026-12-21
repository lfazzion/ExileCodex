//! Estado do armazém: registros, índices por classe, persistência e teto de tamanho.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::PathBuf;

use super::data::{self, Interner, Line, Rec, FLAG_AFK, FLAG_CORRUPTED, FLAG_IB, FLAG_SUSPECT};
use super::ingest::Parsed;
use super::model::ClassModel;
use super::Params;
use crate::trade::Rates;

pub struct Inner {
    pub league: String,
    pub path: Option<PathBuf>,
    pub params: Params,
    pub rates: Rates,
    pub names: Interner,
    pub recs: Vec<Rec>,
    pub ids: HashSet<u64>,
    /// classe -> índices em `recs`
    pub by_class: HashMap<u32, Vec<u32>>,
    /// base -> classe (aprendido dos registros; completa anúncios sem dica de classe)
    pub base_class: HashMap<u32, u32>,
    pub models: HashMap<u32, ClassModel>,
    pub file: Option<File>,
}

fn convert(rates: &Rates, amount: f64, cur: &str) -> f32 {
    rates.to_divine(amount, cur).filter(|d| d.is_finite() && *d > 0.0).unwrap_or(0.0) as f32
}

/// Isca de preço: 1 unidade de moeda não-divine, só em anúncio por sussurro. Compra instantânea
/// barata é preço real (qualquer um pode comprar sem depender do vendedor).
fn suspect(amount: f64, cur: &str, instant: bool) -> bool {
    !instant && crate::trade::is_bait(amount, cur)
}

impl Inner {
    pub fn new(league: &str, path: Option<PathBuf>, rates: Rates, params: Params) -> Inner {
        Inner {
            league: league.to_string(),
            path,
            params,
            rates,
            names: Interner::default(),
            recs: Vec::new(),
            ids: HashSet::new(),
            by_class: HashMap::new(),
            base_class: HashMap::new(),
            models: HashMap::new(),
            file: None,
        }
    }

    /// Carrega o arquivo (se houver). Se passar muito do teto, compacta (mantém os mais recentes).
    pub fn load(&mut self) {
        let Some(path) = self.path.clone() else { return };
        let bytes = std::fs::read(&path).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let mut lines = 0usize;
        let rates = self.rates.clone();
        let have_rates = rates.exalted_per_divine > 0.0 || rates.chaos_per_divine > 0.0 || !rates.others.is_empty();
        lines += data::for_each_line(&text, |l| {
            if self.ids.contains(&l.i) {
                return;
            }
            let div = if have_rates {
                let d = convert(&rates, l.a as f64, &l.u);
                if d > 0.0 { d } else { l.d }
            } else {
                l.d
            };
            let stats: Vec<(u32, f32, u8)> = l.s.iter().map(|(id, v, t)| (self.names.id(id), *v, *t)).collect();
            let class = self.names.id(&l.c);
            let base = self.names.id(&l.b);
            let cur = self.names.id(&l.u);
            let mut flags = if l.x != 0 { FLAG_CORRUPTED } else { 0 };
            if suspect(l.a as f64, &l.u, l.m & 1 != 0) {
                flags |= FLAG_SUSPECT;
            }
            if l.m & 1 != 0 {
                flags |= FLAG_IB;
            }
            if l.m & 2 != 0 {
                flags |= FLAG_AFK;
            }
            self.push_rec(Rec { id: l.i, ts: l.t, class, base, ilvl: l.l, flags, stats: sorted(stats), amount: l.a, cur, div, seller: l.h, fee: l.e });
        });
        if self.recs.len() > self.params.cap + self.params.cap / 4 || lines > self.recs.len() + self.recs.len() / 2 + 1000 {
            self.compact(true);
        }
    }

    fn push_rec(&mut self, r: Rec) {
        let ix = self.recs.len() as u32;
        self.ids.insert(r.id);
        self.by_class.entry(r.class).or_default().push(ix);
        self.base_class.insert(r.base, r.class);
        self.recs.push(r);
    }

    /// Descarta os mais antigos até o teto e reconstrói os índices; opcionalmente reescreve o arquivo.
    pub fn compact(&mut self, rewrite_file: bool) {
        let cap = self.params.cap;
        if self.recs.len() > cap {
            let drop = self.recs.len() - cap;
            self.recs.drain(..drop);
        }
        self.ids.clear();
        self.by_class.clear();
        self.models.clear();
        let recs = std::mem::take(&mut self.recs);
        for r in recs {
            self.push_rec(r);
        }
        if rewrite_file {
            if let Some(path) = self.path.clone() {
                self.file = None;
                let mut text = String::with_capacity(self.recs.len() * 220);
                for r in &self.recs {
                    text.push_str(&data::line_json(&self.line_of(r)));
                }
                let _ = data::rewrite(&path, &text);
            }
        }
    }

    fn line_of(&self, r: &Rec) -> Line<'_> {
        Line {
            i: r.id,
            t: r.ts,
            c: self.names.name(r.class).into(),
            b: self.names.name(r.base).into(),
            l: r.ilvl,
            x: r.corrupted() as u8,
            s: r.stats.iter().map(|(s, v, t)| (self.names.name(*s), *v, *t)).collect(),
            a: r.amount,
            u: self.names.name(r.cur).into(),
            d: r.div,
            h: r.seller,
            m: (r.instant() as u8) | ((r.afk() as u8) << 1),
            e: r.fee,
        }
    }

    /// Insere um anúncio novo. `false` se for repetido ou se a classe não puder ser determinada.
    pub fn ingest(&mut self, p: Parsed, now: u32, persist: bool) -> bool {
        if self.ids.contains(&p.id) {
            return false;
        }
        let base = self.names.id(&p.base);
        let class = match p.class.as_deref() {
            Some(c) => self.names.id(c),
            None => match self.base_class.get(&base) {
                Some(&c) => c,
                None => return false,
            },
        };
        let stats: Vec<(u32, f32, u8)> = p.stats.iter().map(|(id, v, t)| (self.names.id(id), *v, *t)).collect();
        let mut flags = if p.corrupted { FLAG_CORRUPTED } else { 0 };
        if suspect(p.amount, &p.currency, p.instant) {
            flags |= FLAG_SUSPECT;
        }
        if p.instant {
            flags |= FLAG_IB;
        }
        if p.afk {
            flags |= FLAG_AFK;
        }
        let cur = self.names.id(&p.currency);
        let rec = Rec {
            id: p.id,
            ts: now,
            class,
            base,
            ilvl: p.ilvl,
            flags,
            stats: sorted(stats),
            amount: p.amount as f32,
            cur,
            div: convert(&self.rates, p.amount, &p.currency),
            seller: p.seller,
            fee: p.fee,
        };
        if persist && self.path.is_some() {
            let text = data::line_json(&self.line_of(&rec));
            if let Some(path) = self.path.clone() {
                let _ = data::append(&mut self.file, &path, &text);
            }
        }
        self.push_rec(rec);
        if self.recs.len() > self.params.cap + self.params.cap / 4 {
            self.compact(true);
        }
        true
    }

    /// Recalcula o preço em divine de todos os registros com as taxas atuais.
    pub fn reprice(&mut self) {
        for r in &mut self.recs {
            let d = convert(&self.rates, r.amount as f64, self.names.name(r.cur));
            if d > 0.0 || r.div == 0.0 {
                r.div = d;
            }
        }
        self.models.clear();
    }
}

fn sorted(mut v: Vec<(u32, f32, u8)>) -> Box<[(u32, f32, u8)]> {
    v.sort_by_key(|x| x.0);
    v.dedup_by_key(|x| x.0);
    v.into_boxed_slice()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_buyout_at_one_unit_is_not_suspect() {
        assert!(suspect(1.0, "exalted", false));
        assert!(!suspect(1.0, "exalted", true));
        assert!(!suspect(1.0, "divine", false));
        assert!(!suspect(2.0, "exalted", false));
        let mut s = Inner::new("L", None, Rates { exalted_per_divine: 200.0, ..Rates::default() }, Params::default());
        let mk = |id: u64, instant: bool| Parsed {
            id,
            class: Some("accessory.ring".into()),
            base: "Ruby Ring".into(),
            ilvl: 80,
            corrupted: false,
            stats: vec![],
            amount: 1.0,
            currency: "exalted".into(),
            seller: 0,
            instant,
            fee: if instant { 100 } else { 0 },
            afk: false,
        };
        assert!(s.ingest(mk(1, true), 1, false));
        assert!(s.ingest(mk(2, false), 1, false));
        assert!(!s.recs[0].suspect() && s.recs[0].instant());
        assert!(s.recs[1].suspect() && !s.recs[1].instant());
    }
}

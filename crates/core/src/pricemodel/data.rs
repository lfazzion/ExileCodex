//! Armazém de anúncios: registros compactos em memória e em disco (JSONL, um registro por linha,
//! só acrescenta). Textos repetidos (classe, base, moeda, id de stat) viram inteiros.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const FLAG_CORRUPTED: u8 = 1;
/// Preço de 1 unidade de moeda que não é divine: típico de price-fixer / isca.
pub const FLAG_SUSPECT: u8 = 2;
/// Compra instantânea (aba de mercador, `listing.fee` presente); sem isto, é negociação por sussurro.
pub const FLAG_IB: u8 = 4;
/// Vendedor ausente (afk).
pub const FLAG_AFK: u8 = 8;

/// Registro em memória (≈ 80 bytes + mods).
#[derive(Debug, Clone)]
pub struct Rec {
    pub id: u64,
    /// Segundos Unix em que o anúncio foi visto.
    pub ts: u32,
    pub class: u32,
    pub base: u32,
    pub ilvl: u16,
    pub flags: u8,
    /// (stat internado, valor, tier), ordenado pelo stat.
    pub stats: Box<[(u32, f32, u8)]>,
    pub amount: f32,
    pub cur: u32,
    /// Preço em divine; 0 = moeda sem taxa conhecida (fora do modelo).
    pub div: f32,
    pub seller: u32,
    /// Taxa em ouro da compra instantânea (0 = sem).
    pub fee: u32,
}

impl Rec {
    pub fn corrupted(&self) -> bool {
        self.flags & FLAG_CORRUPTED != 0
    }
    pub fn suspect(&self) -> bool {
        self.flags & FLAG_SUSPECT != 0
    }
    pub fn instant(&self) -> bool {
        self.flags & FLAG_IB != 0
    }
    pub fn afk(&self) -> bool {
        self.flags & FLAG_AFK != 0
    }
    pub fn usable(&self) -> bool {
        self.div > 0.0
    }
}

#[derive(Default, Clone)]
pub struct Interner {
    v: Vec<Box<str>>,
    m: HashMap<Box<str>, u32>,
}

impl Interner {
    pub fn id(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.m.get(s) {
            return i;
        }
        let i = self.v.len() as u32;
        self.v.push(s.into());
        self.m.insert(s.into(), i);
        i
    }
    pub fn get(&self, s: &str) -> Option<u32> {
        self.m.get(s).copied()
    }
    pub fn name(&self, i: u32) -> &str {
        self.v.get(i as usize).map_or("?", |s| &**s)
    }
    pub fn len(&self) -> usize {
        self.v.len()
    }
}

/// Linha do JSONL. Chaves curtas para economizar disco e tempo de leitura.
#[derive(Serialize, Deserialize)]
pub struct Line<'a> {
    /// hash do id do anúncio
    pub i: u64,
    /// quando foi visto (s)
    pub t: u32,
    /// classe (categoria do trade)
    #[serde(borrow)]
    pub c: Cow<'a, str>,
    /// base em inglês
    #[serde(borrow)]
    pub b: Cow<'a, str>,
    /// ilvl
    #[serde(default)]
    pub l: u16,
    /// corrompido (0/1)
    #[serde(default, skip_serializing_if = "is_zero")]
    pub x: u8,
    /// mods: (id de stat, valor, tier)
    #[serde(borrow)]
    pub s: Vec<(&'a str, f32, u8)>,
    /// preço bruto: quantidade e moeda
    pub a: f32,
    #[serde(borrow)]
    pub u: Cow<'a, str>,
    /// preço em divine na época (0 = sem taxa)
    #[serde(default)]
    pub d: f32,
    /// hash do vendedor
    #[serde(default, skip_serializing_if = "is_zero32")]
    pub h: u32,
    /// modo do anúncio: 1 = compra instantânea, 2 = vendedor afk
    #[serde(default, skip_serializing_if = "is_zero")]
    pub m: u8,
    /// taxa em ouro
    #[serde(default, skip_serializing_if = "is_zero32")]
    pub e: u32,
}

fn is_zero(x: &u8) -> bool {
    *x == 0
}
fn is_zero32(x: &u32) -> bool {
    *x == 0
}


pub fn for_each_line<'a>(buf: &'a str, mut f: impl FnMut(Line<'a>)) -> usize {
    let mut total = 0;
    for l in buf.lines() {
        if l.is_empty() {
            continue;
        }
        total += 1;
        if let Ok(line) = serde_json::from_str::<Line>(l) {
            f(line);
        }
    }
    total
}

pub fn line_json(l: &Line) -> String {
    let mut s = serde_json::to_string(l).unwrap_or_default();
    s.push('\n');
    s
}

pub fn append(file: &mut Option<File>, path: &Path, text: &str) -> Result<()> {
    if file.is_none() {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        *file = Some(OpenOptions::new().create(true).append(true).open(path).with_context(|| path.display().to_string())?);
    }
    if let Some(f) = file {
        f.write_all(text.as_bytes())?;
    }
    Ok(())
}

/// Reescreve o arquivo inteiro de forma atômica (tmp + rename).
pub fn rewrite(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("jsonl.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path).or_else(|_| {
        let _ = fs::remove_file(path);
        fs::rename(&tmp, path)
    })?;
    Ok(())
}

/// `%LOCALAPPDATA%\ExileCodex\cache\listings_<liga>.jsonl` (fallback: `./cache/...`).
pub fn default_path(league: &str) -> PathBuf {
    let slug: String = league
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let name = format!("listings_{slug}.jsonl");
    match std::env::var_os("LOCALAPPDATA") {
        Some(p) => PathBuf::from(p).join("ExileCodex").join("cache").join(name),
        None => PathBuf::from("cache").join(name),
    }
}

/// `%LOCALAPPDATA%\ExileCodex\cache` (fallback: `./cache`).
pub fn cache_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(p) => PathBuf::from(p).join("ExileCodex").join("cache"),
        None => PathBuf::from("cache"),
    }
}

/// `%LOCALAPPDATA%\ExileCodex` (fallback: `.`).
pub fn app_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(p) => PathBuf::from(p).join("ExileCodex"),
        None => PathBuf::from("."),
    }
}

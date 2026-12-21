//! Serviço de builds: recebe pedidos de alto nível (texto de build + operação) e responde JSON.
//! É o mesmo código no daemon (atrás do pipe) e no modo em processo (`--no-daemon` / fallback).
//!
//! O PoB tem um só objeto de build por estado Lua. O serviço guarda a build ativa e algumas
//! outras de reserva (campos do objeto, ver `exc.stash_*`), identificadas pelo hash do texto.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Pob, Snap};

/// Builds mantidas (a ativa e as de reserva).
const KEEP: usize = 4;
/// Só coleta lixo depois de crescer tanto desde a última coleta (a coleta custa tempo proporcional ao heap).
const GC_GROWTH: usize = 64 << 20;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WhatifReq {
    pub build: String,
    #[serde(default)]
    pub add_node: Vec<u32>,
    #[serde(default)]
    pub remove_node: Vec<u32>,
    /// (slot, texto do item)
    #[serde(default)]
    pub items: Vec<(String, String)>,
    #[serde(default)]
    pub remove_item: Vec<String>,
    #[serde(default)]
    pub gems: Option<Vec<String>>,
    #[serde(default)]
    pub gem_level: Option<u32>,
    #[serde(default)]
    pub remove_skill: Vec<u32>,
    #[serde(default)]
    pub skill: Option<(u32, Option<u32>)>,
}

/// Pedido ao serviço. `build` é sempre o texto já resolvido (código, XML ou `new:...`), nunca um caminho.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Req {
    Ping,
    Stop,
    /// Retratos de uma ou mais builds (calc, diff, skills usam isto).
    Snap { builds: Vec<String> },
    Whatif(WhatifReq),
    Skills { build: String },
    TreeSearch { build: String, text: String, n: usize },
    /// Efeito de alocar cada nó, um por vez, nas estatísticas `keys`.
    RankNodes { build: String, ids: Vec<u32>, keys: Vec<String> },
    Export { build: String, xml: bool },
    /// Benchmark determinístico: configuração padrão do PoB + perfis de inimigo (`bench::profile`).
    Bench { build: String, profiles: Vec<String> },
}

struct Active {
    hash: u64,
    text: String,
}

pub struct Service {
    pob: Pob,
    active: Option<Active>,
    /// A build ativa foi alterada (whatif): precisa recarregar antes de servir de base.
    dirty: bool,
    /// Reservas, a mais recente primeiro.
    lru: Vec<Active>,
    /// Memória do Lua depois da última coleta.
    gc_floor: usize,
}

pub fn hash_text(t: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.trim().hash(&mut h);
    h.finish()
}

impl Service {
    pub fn open(dir: &Path) -> Result<Service> {
        Ok(Service { pob: Pob::open(dir)?, active: None, dirty: false, lru: Vec::new(), gc_floor: 0 })
    }

    pub fn pob(&self) -> &Pob {
        &self.pob
    }

    /// Deixa a build `text` ativa e limpa, do jeito mais barato: já ativa, de reserva ou carregando.
    fn ensure(&mut self, text: &str) -> Result<()> {
        let h = hash_text(text);
        if let Some(a) = &self.active {
            if a.hash == h {
                if self.dirty {
                    self.reload()?;
                }
                return Ok(());
            }
        }
        if let Some(a) = self.active.take() {
            if !self.dirty {
                self.pob.stash_save(a.hash)?;
                self.lru.insert(0, a);
            }
            self.dirty = false;
        }
        if let Some(i) = self.lru.iter().position(|a| a.hash == h) {
            let a = self.lru.remove(i);
            if self.pob.stash_restore(h)? {
                self.active = Some(a);
                return Ok(());
            }
        }
        while self.lru.len() >= KEEP {
            if let Some(old) = self.lru.pop() {
                self.pob.stash_drop(old.hash)?;
            }
        }
        self.pob.load_text(text)?;
        self.active = Some(Active { hash: h, text: text.trim().to_string() });
        Ok(())
    }

    fn reload(&mut self) -> Result<()> {
        let Some(a) = &self.active else { return Ok(()) };
        let text = a.text.clone();
        if let Err(e) = self.pob.load_text(&text) {
            self.active = None;
            self.dirty = false;
            return Err(e);
        }
        self.dirty = false;
        Ok(())
    }

    /// Chamar depois de entregar a resposta: refaz a base alterada enquanto o cliente trabalha.
    pub fn refresh(&mut self) {
        if self.dirty {
            let _ = self.reload();
        }
    }

    /// Coleta de lixo do Lua (segura a memória do daemon); fazer quando não há pedido esperando.
    pub fn collect_garbage(&mut self) {
        if self.pob.used_memory() > self.gc_floor + GC_GROWTH {
            self.pob.gc();
            self.gc_floor = self.pob.used_memory();
        }
    }

    pub fn handle(&mut self, req: &Req) -> Result<Value> {
        match req {
            Req::Ping => Ok(json!("pong")),
            Req::Stop => Ok(json!("bye")),
            Req::Snap { builds } => {
                let mut out = Vec::new();
                for b in builds {
                    self.ensure(b)?;
                    out.push(Snap::take(&self.pob)?);
                }
                Ok(serde_json::to_value(out)?)
            }
            Req::Whatif(w) => self.whatif(w),
            Req::Skills { build } => {
                self.ensure(build)?;
                Ok(json!({"info": self.pob.info()?, "groups": self.pob.skills()?}))
            }
            Req::TreeSearch { build, text, n } => {
                self.ensure(build)?;
                Ok(serde_json::to_value(self.pob.tree_search(text, *n)?)?)
            }
            Req::RankNodes { build, ids, keys } => {
                self.ensure(build)?;
                let base = self.pob.stats()?;
                let ks: Vec<&str> = keys.iter().map(String::as_str).collect();
                let rows = self.pob.rank_nodes(ids, &ks);
                // O PoB desfaz as alocações; confere que a base voltou ao mesmo estado.
                match self.pob.stats() {
                    Ok(after) if same_stats(&base, &after) => {}
                    _ => self.dirty = true,
                }
                Ok(json!({"base": base, "rows": rows?}))
            }
            Req::Bench { build, profiles } => {
                let defs = profiles
                    .iter()
                    .map(|n| crate::bench::profile(n).ok_or_else(|| anyhow!("perfil '{n}' desconhecido")))
                    .collect::<Result<Vec<_>>>()?;
                self.ensure(build)?;
                let r = self.pob.bench(&defs);
                // A build ficou com a configuração forçada: não serve de base nem de reserva.
                // Descartada aqui (sem recarregar): o próximo pedido carrega o que precisar.
                self.active = None;
                self.dirty = false;
                Ok(serde_json::to_value(r?)?)
            }
            Req::Export { build, xml } => {
                self.ensure(build)?;
                let s = if *xml { self.pob.export_xml()? } else { self.pob.export_code()? };
                Ok(json!(s))
            }
        }
    }

    fn whatif(&mut self, w: &WhatifReq) -> Result<Value> {
        self.ensure(&w.build)?;
        let before = Snap::take(&self.pob)?;
        // A partir daqui a base ativa muda; se algo falhar no meio, `dirty` garante o recarregamento.
        self.dirty = true;
        let pob = &self.pob;
        let mut notes = Vec::new();
        if !w.remove_node.is_empty() {
            notes.push(format!("-{} nós", pob.deallocate_nodes(&w.remove_node)?));
        }
        if !w.add_node.is_empty() {
            notes.push(format!("+{} nós", pob.allocate_nodes(&w.add_node)?));
        }
        for slot in &w.remove_item {
            pob.unequip(slot)?;
            notes.push(format!("{slot} vazio"));
        }
        for (slot, body) in &w.items {
            let name = pob.equip_item(slot, body)?;
            notes.push(format!("{slot}: {name}"));
        }
        for g in &w.remove_skill {
            pob.remove_skill(*g)?;
            notes.push(format!("-grupo {g}"));
        }
        if let Some(list) = &w.gems {
            let idx = pob.add_skill(list, w.gem_level)?;
            notes.push(format!("grupo {idx}: {}", list.join(" + ")));
        }
        if let Some((g, s)) = w.skill {
            pob.set_main_skill(g, s)?;
            notes.push(format!("skill {g}{}", s.map(|s| format!(".{s}")).unwrap_or_default()));
        }
        let after = Snap::take(pob)?;
        Ok(json!({"before": before, "after": after, "notes": notes}))
    }
}

fn same_stats(a: &BTreeMap<String, f64>, b: &BTreeMap<String, f64>) -> bool {
    a.len() == b.len() && a.iter().all(|(k, x)| b.get(k).is_some_and(|y| (x - y).abs() <= 1e-9 * x.abs().max(1.0)))
}

/// Decodifica a resposta `{"ok": ...}` / `{"err": "..."}`.
pub fn decode_reply(line: &str) -> Result<Value> {
    let mut v: Value = serde_json::from_str(line).context("resposta inválida do serviço")?;
    if let Some(e) = v.get("err").and_then(Value::as_str) {
        bail!("{e}");
    }
    v.get_mut("ok").map(Value::take).ok_or_else(|| anyhow!("resposta sem ok"))
}

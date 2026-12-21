//! Path of Building PoE2 headless em LuaJIT embutido.
//! Subcomando `exc build`. Dono: agente da frente build.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use mlua::{Lua, LuaSerdeExt, StdLib};

pub mod bench;
pub mod codec;
pub mod daemon;
pub mod install;
pub mod optimize;
pub mod service;
pub mod synergy;

const BOOT: &str = include_str!("../lua/boot.lua");
const HELPERS: &str = include_str!("../lua/exc.lua");

/// mlua::Error não é Send; converte para anyhow pela mensagem (com traceback do Lua).
trait L<T> {
    fn l(self) -> Result<T>;
}
impl<T> L<T> for mlua::Result<T> {
    fn l(self) -> Result<T> {
        self.map_err(|e| {
            // O traceback do Lua é ruído para quem usa a CLI; a primeira parte tem a mensagem.
            let m = e.to_string();
            anyhow!("{}", m.split("\nstack traceback:").next().unwrap_or(&m).trim_end())
        })
    }
}

pub struct Pob {
    lua: Lua,
    #[allow(dead_code)]
    dir: PathBuf,
}

impl Pob {
    /// Abre o PoB instalado em `dir` (contém `src/` e `runtime/lua/`). Lento (carrega todos os dados do jogo).
    /// Muda o diretório atual do processo para `<dir>/src` (o PoB carrega módulos por caminho relativo).
    pub fn open(dir: &Path) -> Result<Pob> {
        let dir = dir.canonicalize().with_context(|| format!("PoB não encontrado em {}", dir.display()))?;
        let src = dir.join("src");
        if !src.join("Launch.lua").exists() {
            return Err(anyhow!("{} não tem src/Launch.lua; rode `exc build setup`", dir.display()));
        }
        std::env::set_current_dir(&src)?;
        let userdir = dir.join("user");
        std::fs::create_dir_all(&userdir)?;
        let lua = Lua::new_with(StdLib::ALL_SAFE, mlua::LuaOptions::default()).l()?;
        install_natives(&lua, &userdir).l()?;
        lua.load(BOOT).set_name("=boot").exec().l()?;
        lua.load(HELPERS).set_name("=exc").exec().l()?;
        Ok(Pob { lua, dir })
    }

    pub fn used_memory(&self) -> usize {
        self.lua.used_memory()
    }

    /// Coleta de lixo completa do Lua (o daemon faz isso enquanto espera, para a memória não inflar).
    pub fn gc(&self) {
        let _ = self.lua.gc_collect();
        let _ = self.lua.gc_collect();
    }

    /// Executa Lua arbitrário no estado do PoB (depuração).
    pub fn eval(&self, code: &str) -> Result<String> {
        let v: mlua::Value = self.lua.load(code).eval().l()?;
        Ok(match v {
            mlua::Value::String(s) => s.to_string_lossy().to_string(),
            v => format!("{v:?}"),
        })
    }
}

/// Funções do SimpleGraphic que o modo headless não implementa de verdade.
fn install_natives(lua: &Lua, userdir: &Path) -> mlua::Result<()> {
    let exc = lua.create_table()?;
    exc.set("userdir", userdir.to_string_lossy().replace('\\', "/"))?;
    let start = std::time::Instant::now();
    exc.set("time", lua.create_function(move |_, ()| Ok(start.elapsed().as_millis() as u64))?)?;
    exc.set(
        "inflate",
        lua.create_function(|lua, data: mlua::LuaString| match codec::zlib_decompress(&data.as_bytes()) {
            Some(v) => Ok((Some(lua.create_string(&v)?), None)),
            None => Ok((None, Some("dados deflate inválidos".to_string()))),
        })?,
    )?;
    exc.set(
        "deflate",
        lua.create_function(|lua, (data, _gzip): (mlua::LuaString, Option<bool>)| {
            lua.create_string(codec::zlib_compress(&data.as_bytes()))
        })?,
    )?;
    exc.set(
        "makedir",
        lua.create_function(|_, p: String| match std::fs::create_dir_all(&p) {
            Ok(()) => Ok((Some(true), None)),
            Err(e) => Ok((None, Some(e.to_string()))),
        })?,
    )?;
    lua.globals().set("__exc", exc)
}

// ---------------------------------------------------------------------------------------------
// API de alto nível

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct Info {
    pub class: String,
    pub ascend: String,
    pub level: u32,
    pub tree: String,
    pub points: u32,
    pub skill: String,
    pub group: u32,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct NodeHit {
    pub id: u32,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub asc: String,
    pub stats: String,
    pub alloc: bool,
    /// Nós que faltam alocar até chegar nele (-1 = inalcançável agora).
    pub dist: i32,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct SkillGroup {
    pub index: u32,
    pub label: String,
    pub gems: String,
    pub active: String,
    pub enabled: bool,
}

/// Linha da barra lateral do PoB: nome interno, rótulo e valor.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct DisplayStat {
    pub stat: String,
    pub label: String,
    pub value: f64,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct RankRow {
    pub id: u32,
    /// Nós alocados no total (o candidato mais o caminho até ele).
    pub cost: u32,
    pub stats: std::collections::BTreeMap<String, f64>,
}

impl Pob {
    fn call<A, R>(&self, f: &str, args: A) -> Result<R>
    where
        A: mlua::IntoLuaMulti,
        R: mlua::FromLuaMulti,
    {
        let exc: mlua::Table = self.lua.globals().get("exc").l()?;
        let func: mlua::Function = exc.get(f).l()?;
        func.call::<R>(args).l()
    }

    /// Build nova e vazia: classe e ascendência em inglês (ex. "Witch", "Infernalist"; "" = padrão).
    pub fn new_build(&self, class: &str, ascend: &str, level: u32) -> Result<()> {
        self.call("new", (class, ascend, level))
    }

    /// Código de build (pobb.in/pastebin: base64url + zlib) ou XML.
    pub fn load_build_code(&self, code: &str) -> Result<()> {
        let xml = codec::code_to_xml(code).ok_or_else(|| anyhow!("código de build inválido (base64/zlib)"))?;
        self.load_build_xml(&xml)
    }

    pub fn load_build_xml(&self, xml: &str) -> Result<()> {
        self.ensure_trees(xml)?;
        self.call("load_xml", (xml, "build"))
    }

    /// Builds antigas usam árvores antigas (`treeVersion="0_3"`): baixa a que faltar.
    fn ensure_trees(&self, xml: &str) -> Result<()> {
        let tag = self.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut vers: Vec<&str> = Vec::new();
        let mut rest = xml;
        while let Some(i) = rest.find("treeVersion=\"") {
            rest = &rest[i + 13..];
            if let Some(j) = rest.find('"') {
                vers.push(&rest[..j]);
            }
        }
        // `<Spec` sem treeVersion usa a primeira versão da lista.
        if xml.matches("<Spec ").count() > vers.len() {
            vers.push("0_1");
        }
        vers.sort();
        vers.dedup();
        for v in vers {
            install::ensure_tree(&self.dir, &tag, v)?;
        }
        Ok(())
    }

    /// Carrega código, XML, arquivo (.xml ou com o código) ou `new:Classe[/Ascendência][@nível]` (build vazia).
    pub fn load_auto(&self, arg: &str) -> Result<()> {
        let t = arg.trim();
        if t.starts_with("new:") {
            return self.load_text(t);
        }
        let text;
        let t = if !t.contains('\n') && !t.starts_with('<') && Path::new(t).is_file() {
            text = std::fs::read_to_string(t).with_context(|| format!("lendo {t}"))?;
            text.trim()
        } else {
            t
        };
        self.load_text(t)
    }

    /// Como `load_auto`, mas nunca trata o texto como caminho de arquivo (o daemon tem outro diretório atual).
    pub fn load_text(&self, arg: &str) -> Result<()> {
        let t = arg.trim();
        if let Some(spec) = t.strip_prefix("new:") {
            let (cls, lvl) = spec.split_once('@').unwrap_or((spec, "1"));
            let (cls, asc) = cls.split_once('/').unwrap_or((cls, ""));
            return self.new_build(cls.trim(), asc.trim(), lvl.trim().parse().context("nível inválido em new:")?);
        }
        if t.starts_with('<') { self.load_build_xml(t) } else { self.load_build_code(t) }
    }

    /// Todas as saídas numéricas do cálculo principal (nomes internos do PoB).
    pub fn stats(&self) -> Result<std::collections::BTreeMap<String, f64>> {
        let m: std::collections::HashMap<String, f64> = self.call("stats", ())?;
        Ok(m.into_iter().collect())
    }

    /// Estatísticas da barra lateral do PoB (as que a interface mostra), com rótulo.
    pub fn display_stats(&self) -> Result<Vec<DisplayStat>> {
        let v: mlua::Value = self.call("display", ())?;
        let rows: Vec<(String, String, f64)> = self.lua.from_value(v).l()?;
        Ok(rows.into_iter().map(|(stat, label, value)| DisplayStat { stat, label, value }).collect())
    }

    pub fn info(&self) -> Result<Info> {
        let v: mlua::Value = self.call("info", ())?;
        self.lua.from_value(v).l()
    }

    pub fn export_xml(&self) -> Result<String> {
        self.call("export_xml", ())
    }

    /// Código de build importável no PoB (colar em Import/Export > Import from code).
    pub fn export_code(&self) -> Result<String> {
        Ok(codec::xml_to_code(&self.export_xml()?))
    }

    /// Aloca nós pelo id, com o caminho mais curto desde a árvore atual. Devolve quantos nós foram adicionados.
    pub fn allocate_nodes(&self, ids: &[u32]) -> Result<i64> {
        self.call("alloc", ids.to_vec())
    }

    /// Desaloca nós (e os que dependem só deles). Devolve quantos nós saíram.
    pub fn deallocate_nodes(&self, ids: &[u32]) -> Result<i64> {
        self.call("dealloc", ids.to_vec())
    }

    pub fn allocated_nodes(&self) -> Result<Vec<u32>> {
        self.call("alloc_list", ())
    }

    pub fn tree_search(&self, query: &str, limit: usize) -> Result<Vec<NodeHit>> {
        let v: mlua::Value = self.call("tree_search", (query, limit))?;
        self.lua.from_value(v).l()
    }

    /// Equipa item (texto PoB/Ctrl+C em inglês) no slot ("Weapon 1", "Helmet", "Ring 1"...). Devolve o nome.
    pub fn equip_item(&self, slot: &str, item_text: &str) -> Result<String> {
        self.call("equip", (slot, item_text))
    }

    pub fn unequip(&self, slot: &str) -> Result<()> {
        self.call("unequip", slot)
    }

    pub fn skills(&self) -> Result<Vec<SkillGroup>> {
        let v: mlua::Value = self.call("skills", ())?;
        self.lua.from_value(v).l()
    }

    /// Mede o efeito de alocar cada nó candidato isoladamente (com o caminho até ele) nas estatísticas `keys`.
    pub fn rank_nodes(&self, ids: &[u32], keys: &[&str]) -> Result<Vec<RankRow>> {
        let v: mlua::Value = self.call("rank", (ids.to_vec(), keys.to_vec()))?;
        self.lua.from_value(v).l()
    }

    /// Cria um grupo com a gema ativa e os suportes (nomes em inglês) e o torna a habilidade principal. Devolve o índice.
    pub fn add_skill(&self, gems: &[String], level: Option<u32>) -> Result<u32> {
        self.call("add_skill", (gems.to_vec(), level))
    }

    pub fn remove_skill(&self, group: u32) -> Result<()> {
        self.call("remove_skill", group)
    }

    /// Define o grupo de gemas (1-based) e, opcionalmente, a habilidade ativa dentro dele (1-based).
    pub fn set_main_skill(&self, group: u32, skill: Option<u32>) -> Result<()> {
        self.call("set_main_skill", (group, skill))
    }
}

impl Pob {
    /// Guarda a build carregada sob `key` (o PoB tem um só objeto de build; os campos ficam de reserva).
    pub fn stash_save(&self, key: u64) -> Result<()> {
        self.call("stash_save", key.to_string())
    }

    /// Recoloca a build guardada. `false` = não havia.
    pub fn stash_restore(&self, key: u64) -> Result<bool> {
        self.call("stash_restore", key.to_string())
    }

    pub fn stash_drop(&self, key: u64) -> Result<()> {
        self.call("stash_drop", key.to_string())
    }
}

/// Retrato da build calculada: tudo que `calc`, `diff` e `whatif` mostram.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct Snap {
    pub info: Info,
    pub display: Vec<DisplayStat>,
    pub raw: std::collections::BTreeMap<String, f64>,
}

impl Snap {
    pub fn take(pob: &Pob) -> Result<Snap> {
        Ok(Snap { info: pob.info()?, display: pob.display_stats()?, raw: pob.stats()? })
    }
}

impl Pob {
    /// Benchmark: descarta a Configuration da build, aplica cada perfil e lê as estatísticas.
    /// Deixa a build no estado do último perfil: quem chama deve descartá-la (recarregar) depois.
    pub fn bench(&self, profiles: &[bench::ProfileDef]) -> Result<bench::RawBench> {
        let defs: Vec<serde_json::Value> = profiles.iter().map(bench::ProfileDef::to_lua_json).collect();
        let arg = self.lua.to_value(&defs).l()?;
        let v: mlua::Value = self.call("bench", arg)?;
        self.lua.from_value(v).l()
    }
}

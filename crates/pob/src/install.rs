//! Instalação do Path of Building PoE2 (só o necessário para rodar headless).
//!
//! A release oficial tem ~500 MB (imagens da árvore). Aqui baixamos de raw.githubusercontent.com só os
//! `.lua` de programa e de `runtime/lua` listados no `manifest.xml` da própria tag (~1500 arquivos, ~70 MB
//! descomprimidos, ~12 MB na rede). Não usa a API do GitHub (limite de 60 req/h sem token).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use anyhow::{Context, Result, anyhow, bail};

pub const REPO: &str = "PathOfBuildingCommunity/PathOfBuilding-PoE2";
/// Release fixada: a mais nova que suporta o PoE2 1.0 (árvore `1_0`) quando esta versão foi escrita.
pub const PINNED_TAG: &str = "v0.27.0";
const WORKERS: usize = 16;

/// Raiz de dados do ExileCodex (%LOCALAPPDATA%\ExileCodex).
pub fn data_root() -> PathBuf {
    if let Some(p) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(p).join("ExileCodex");
    }
    if let Some(p) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(p).join("ExileCodex");
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share/ExileCodex")
}

pub fn pob_root() -> PathBuf {
    data_root().join("pob")
}

/// Diretório da instalação ativa (`pob/current.txt` aponta para a tag), se houver e estiver completa.
pub fn installed_dir() -> Option<PathBuf> {
    let tag = std::fs::read_to_string(pob_root().join("current.txt")).ok()?;
    let dir = pob_root().join(tag.trim());
    dir.join("COMPLETE").exists().then_some(dir)
}

pub fn installed_tag() -> Option<String> {
    installed_dir().and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build()
        .into()
}

fn get_bytes(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>> {
    let mut last = None;
    for attempt in 0..3 {
        match agent.get(url).call() {
            Ok(mut r) => {
                return r.body_mut().with_config().limit(256 << 20).read_to_vec().map_err(Into::into);
            }
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(400 * (attempt + 1)));
            }
        }
    }
    Err(anyhow!("{url}: {}", last.unwrap()))
}

fn raw_url(tag: &str, path: &str) -> String {
    let p = path.replace('%', "%25").replace(' ', "%20").replace('{', "%7B").replace('}', "%7D").replace('#', "%23");
    format!("https://raw.githubusercontent.com/{REPO}/{tag}/{p}")
}

/// Tag mais nova: lida do `manifest.xml` do branch `dev` (versão X.Y.Z -> tag vX.Y.Z), sem usar a API.
pub fn latest_tag() -> Result<String> {
    let b = get_bytes(&agent(), &raw_url("dev", "manifest.xml"))?;
    let t = String::from_utf8_lossy(&b);
    let n = t
        .split("<Version number=\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .context("manifest sem versão")?;
    Ok(format!("v{n}"))
}

/// Caminhos (relativos à raiz do repositório) que o modo headless precisa, lidos do manifest.
fn wanted_from_manifest(manifest: &str) -> Vec<String> {
    // `_SimpleGraphic.def.lua` (stubs da API gráfica) não consta no manifest.
    let mut out = vec!["manifest.xml".to_string(), "src/_SimpleGraphic.def.lua".to_string()];
    for line in manifest.lines() {
        let Some(name) = line.split("<File name=\"").nth(1).and_then(|r| r.split('"').next()) else { continue };
        let part = line.split("part=\"").nth(1).and_then(|r| r.split('"').next()).unwrap_or("");
        match part {
            // Dados, módulos e classes (lua). Imagens/`.zst` ficam de fora.
            "program" if name.ends_with(".lua") => out.push(format!("src/{name}")),
            "runtime" if name.starts_with("lua/") && name.ends_with(".lua") => out.push(format!("runtime/{name}")),
            _ => {}
        }
    }
    out
}

pub struct SetupReport {
    pub tag: String,
    pub dir: PathBuf,
    pub files: usize,
    pub downloaded_files: usize,
    pub bytes: u64,
    pub secs: f64,
}

/// Baixa e instala `tag` (ou a fixada). Idempotente: pula arquivos já presentes.
pub fn setup(tag: Option<&str>, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<SetupReport> {
    let t0 = std::time::Instant::now();
    let tag = tag.unwrap_or(PINNED_TAG).to_string();
    let ag = agent();
    let manifest = get_bytes(&ag, &raw_url(&tag, "manifest.xml")).with_context(|| format!("manifest.xml da tag {tag}"))?;
    let files = wanted_from_manifest(&String::from_utf8_lossy(&manifest));
    let dir = pob_root().join(&tag);
    std::fs::create_dir_all(&dir)?;
    let _ = std::fs::remove_file(dir.join("COMPLETE"));
    std::fs::write(dir.join("manifest.xml"), &manifest)?;

    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let fetched = AtomicUsize::new(0);
    let net = AtomicU64::new(0);
    let errors = std::sync::Mutex::new(Vec::<String>::new());
    let total = files.len();
    std::thread::scope(|s| {
        for _ in 0..WORKERS.min(total.max(1)) {
            s.spawn(|| {
                let ag = agent();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = files.get(i) else { break };
                    let dest = dir.join(path);
                    if std::fs::metadata(&dest).map(|m| m.len() > 0).unwrap_or(false) {
                        // já baixado
                    } else {
                        match get_bytes(&ag, &raw_url(&tag, path)) {
                            Ok(data) => {
                                let _ = std::fs::create_dir_all(dest.parent().unwrap());
                                let tmp = dest.with_extension("part");
                                if let Err(e) = std::fs::write(&tmp, &data).and_then(|_| std::fs::rename(&tmp, &dest)) {
                                    errors.lock().unwrap().push(format!("{path}: {e}"));
                                }
                                net.fetch_add(data.len() as u64, Ordering::Relaxed);
                                fetched.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => errors.lock().unwrap().push(e.to_string()),
                        }
                    }
                    let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if d % 100 == 0 || d == total {
                        progress(d, total);
                    }
                }
            });
        }
    });
    let errs = errors.into_inner().unwrap();
    if !errs.is_empty() {
        bail!("{} arquivos falharam, ex.: {}", errs.len(), errs[0]);
    }
    // Árvore atual: a última de `treeVersionList` em GameVersions.lua (1_0 nesta tag). As antigas vêm sob demanda.
    let gv = std::fs::read_to_string(dir.join("src/GameVersions.lua"))?;
    let latest = gv
        .lines()
        .find_map(|l| l.trim().strip_prefix("treeVersionList = {"))
        .and_then(|l| l.split(',').next_back().map(|s| s.trim().trim_end_matches('}').trim().trim_matches('"').to_string()))
        .unwrap_or_else(|| "1_0".into());
    let tree_new = ensure_tree(&dir, &tag, &latest)?;
    std::fs::write(dir.join("COMPLETE"), &tag)?;
    std::fs::write(pob_root().join("current.txt"), &tag)?;
    Ok(SetupReport {
        tag,
        dir,
        files: total + 1,
        downloaded_files: fetched.load(Ordering::Relaxed) + tree_new as usize,
        bytes: net.load(Ordering::Relaxed),
        secs: t0.elapsed().as_secs_f64(),
    })
}

/// Garante `src/TreeData/<ver>/tree.lua` (builds antigas usam árvores antigas; baixa sob demanda).
pub fn ensure_tree(dir: &Path, tag: &str, ver: &str) -> Result<bool> {
    if !ver.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("versão de árvore inválida: {ver}");
    }
    let dest = dir.join(format!("src/TreeData/{ver}/tree.lua"));
    if dest.exists() {
        return Ok(false);
    }
    let data = get_bytes(&agent(), &raw_url(tag, &format!("src/TreeData/{ver}/tree.lua")))
        .with_context(|| format!("baixando a árvore {ver}"))?;
    std::fs::create_dir_all(dest.parent().unwrap())?;
    std::fs::write(&dest, data)?;
    Ok(true)
}

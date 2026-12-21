//! Tempo de mapas a partir do `Client.txt` do jogo (somente leitura; nunca escreve nos arquivos do jogo).
//!
//! Formatos usados (cliente pt-BR; o prefixo é `AAAA/MM/DD HH:MM:SS <ms> <id> [NIVEL Client <pid>]`):
//! - `Generating level N area "<id>" with seed S`: a cada carga de área. Cidades usam seed 1.
//! - `: Você entrou em <área>.` / `: You have entered <area>.`: nome da área (quando o cliente registra).
//! - `: <Nome> (<Classe>) chegou ao nível N` / `has reached level N`: personagem ativo e nível.
//! - `: <Nome> morreu.` / `has been slain.`: morte.
//!
//! Regras de corrida: começa ao gerar uma área de mapa (id começando com `Map`); sair para
//! esconderijo/cidade/outra área só pausa o relógio; voltar à mesma instância (mesma seed) continua a
//! mesma corrida; entrar em outra seed de mapa, ou passar mais de 10 min fora, fecha a corrida.
//! Corridas com menos de 20 s dentro do mapa são descartadas.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Sem voltar ao mapa por tanto tempo, a corrida é dada como encerrada.
const STALE_SECS: u64 = 600;
/// Menos que isto dentro do mapa não conta como corrida.
const MIN_RUN_SECS: u64 = 20;
/// Janela lida do fim do log ao abrir (o resto é contexto antigo).
const INITIAL_WINDOW: u64 = 4 * 1024 * 1024;
/// Intervalo entre corridas além disto não conta como tempo de jogo.
const GAP_CAP_SECS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// Entrada no mapa e saída final (segundos locais do relógio do log, sem fuso).
    pub start: u64,
    pub end: u64,
    /// Tempo dentro do mapa (sem as idas ao esconderijo).
    pub secs: u64,
    pub area: String,
    pub name: String,
    pub level: u32,
    pub seed: u64,
    pub deaths: u32,
    /// Hash (FNV-1a) do nome do personagem: chave local, o nome não é guardado.
    pub char_key: String,
    pub day: String,
}

// ---------- tempo ----------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `AAAA/MM/DD HH:MM:SS` no começo da linha -> segundos (relógio local do log).
pub fn parse_ts(line: &str) -> Option<u64> {
    let b = line.as_bytes();
    if b.len() < 19 || b[4] != b'/' || b[7] != b'/' || b[10] != b' ' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |a: usize, z: usize| line.get(a..z)?.parse::<i64>().ok();
    let days = days_from_civil(n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let t = days * 86400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    u64::try_from(t).ok()
}

/// `AAAA-MM-DD` de um instante em segundos do log.
pub fn day_of(ts: u64) -> String {
    let (y, m, d) = civil_from_days((ts / 86400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn char_key(name: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

// ---------- classificação de áreas ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Map,
    Safe,
    Other,
}

fn classify(id: &str) -> Kind {
    let l = id.to_ascii_lowercase();
    if l.contains("hideout") || l.contains("town") {
        Kind::Safe
    } else if l.starts_with("map") {
        Kind::Map
    } else {
        Kind::Other
    }
}

/// `Generating level N area "id" with seed S` -> (nível, id, seed).
fn parse_generating(line: &str) -> Option<(u32, &str, u64)> {
    let rest = line.split("Generating level ").nth(1)?;
    let (lvl, rest) = rest.split_once(" area \"")?;
    let (id, rest) = rest.split_once('"')?;
    let seed = rest.split("with seed ").nth(1)?.trim().parse().ok()?;
    Some((lvl.trim().parse().ok()?, id, seed))
}

/// Texto das mensagens de sistema (`] : texto`); chat (`] #Nome: ...`) fica de fora.
fn system_text(line: &str) -> Option<&str> {
    line.split_once("] : ").map(|(_, t)| t.trim())
}

fn single_token(s: &str) -> bool {
    !s.is_empty() && !s.contains(char::is_whitespace)
}

fn parse_entered(t: &str) -> Option<&str> {
    for p in ["Você entrou em ", "Você entrou na ", "Você entrou no ", "You have entered "] {
        if let Some(r) = t.strip_prefix(p) {
            let r = r.trim().trim_end_matches('.').trim();
            let l = r.to_lowercase();
            if r.is_empty() || l.contains("canal") || l.contains("channel") || l.contains("chat") {
                return None;
            }
            return Some(r);
        }
    }
    None
}

fn parse_level_up(t: &str) -> Option<&str> {
    let name = t.split_once(" (")?.0;
    if single_token(name) && (t.contains(" chegou ao nível ") || t.contains(" is now level ") || t.contains(" has reached level ")) {
        Some(name)
    } else {
        None
    }
}

fn parse_death(t: &str) -> Option<&str> {
    let name = t.strip_suffix(" morreu.").or_else(|| t.strip_suffix(" has been slain."))?;
    single_token(name).then_some(name)
}

// ---------- máquina de estados ----------

struct Open {
    area: String,
    name: String,
    level: u32,
    seed: u64,
    start: u64,
    acc: u64,
    inside: Option<u64>,
    left: u64,
    deaths: u32,
    char_name: Option<String>,
}

impl Open {
    fn leave(&mut self, ts: u64) {
        if let Some(e) = self.inside.take() {
            self.acc += ts.saturating_sub(e);
            self.left = ts;
        }
    }
}

#[derive(Default)]
pub struct Parser {
    cur_char: Option<String>,
    open: Option<Open>,
    pub last_ts: u64,
    pub out: Vec<Run>,
}

impl Parser {
    pub fn new() -> Parser {
        Parser::default()
    }

    fn finalize(&mut self, ts: u64) {
        let Some(mut o) = self.open.take() else { return };
        o.leave(ts);
        if o.acc < MIN_RUN_SECS {
            return;
        }
        self.out.push(Run {
            start: o.start,
            end: o.left,
            secs: o.acc,
            name: if o.name.is_empty() { o.area.clone() } else { o.name },
            area: o.area,
            level: o.level,
            seed: o.seed,
            deaths: o.deaths,
            char_key: o.char_name.as_deref().map(char_key).unwrap_or_default(),
            day: day_of(o.start),
        });
    }

    pub fn feed(&mut self, line: &str) {
        let Some(ts) = parse_ts(line) else { return };
        if ts > self.last_ts {
            self.last_ts = ts;
        }
        if let Some(o) = &self.open {
            if o.inside.is_none() && ts.saturating_sub(o.left) > STALE_SECS {
                self.finalize(ts);
            }
        }
        if let Some((level, id, seed)) = parse_generating(line) {
            match classify(id) {
                Kind::Map => {
                    if let Some(o) = self.open.as_mut().filter(|o| o.seed == seed && o.area == id) {
                        if o.inside.is_none() {
                            o.inside = Some(ts);
                        }
                    } else {
                        self.finalize(ts);
                        self.open = Some(Open {
                            area: id.to_string(),
                            name: String::new(),
                            level,
                            seed,
                            start: ts,
                            acc: 0,
                            inside: Some(ts),
                            left: ts,
                            deaths: 0,
                            char_name: self.cur_char.clone(),
                        });
                    }
                }
                Kind::Safe | Kind::Other => {
                    if let Some(o) = self.open.as_mut() {
                        o.leave(ts);
                    }
                }
            }
            return;
        }
        let Some(t) = system_text(line) else { return };
        if let Some(n) = parse_entered(t) {
            if let Some(o) = self.open.as_mut().filter(|o| o.inside.is_some() && o.name.is_empty()) {
                o.name = n.to_string();
            }
        } else if let Some(n) = parse_level_up(t) {
            self.cur_char = Some(n.to_string());
            if let Some(o) = self.open.as_mut().filter(|o| o.char_name.is_none()) {
                o.char_name = Some(n.to_string());
            }
        } else if let Some(n) = parse_death(t) {
            let mine = self.cur_char.as_deref().is_none_or(|c| c == n);
            if mine {
                self.cur_char = Some(n.to_string());
                if let Some(o) = self.open.as_mut().filter(|o| o.inside.is_some()) {
                    o.deaths += 1;
                    o.char_name.get_or_insert_with(|| n.to_string());
                }
            }
        }
    }

    /// Fecha a corrida pendente se já passou o tempo limite (chamada no sondador, sem linha nova).
    pub fn flush_stale(&mut self, now_log_ts: u64) {
        if self.open.as_ref().is_some_and(|o| o.inside.is_none() && now_log_ts.saturating_sub(o.left) > STALE_SECS) {
            self.finalize(now_log_ts);
        }
    }

    pub fn take(&mut self) -> Vec<Run> {
        std::mem::take(&mut self.out)
    }
}

// ---------- leitura incremental ----------

/// Onde procurar o `Client.txt`: o caminho do config, depois as instalações usuais.
pub fn find_client_log(configured: Option<&str>) -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = Vec::new();
    if let Some(p) = configured.map(str::trim).filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        if p.is_dir() {
            c.push(p.join("Client.txt"));
        } else {
            c.push(p);
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(v) = std::env::var_os(var) {
            roots.push(PathBuf::from(v));
        }
    }
    roots.push(PathBuf::from(r"C:\Program Files (x86)"));
    for d in ['C', 'D', 'E', 'F'] {
        roots.push(PathBuf::from(format!(r"{d}:\SteamLibrary")));
        roots.push(PathBuf::from(format!(r"{d}:\Steam")));
        roots.push(PathBuf::from(format!(r"{d}:\Games")));
    }
    for r in &roots {
        for rel in [
            r"Steam\steamapps\common\Path of Exile 2",
            r"steamapps\common\Path of Exile 2",
            r"Grinding Gear Games\Path of Exile 2",
            "Path of Exile 2",
        ] {
            for logs in ["logs", "Logs"] {
                c.push(r.join(rel).join(logs).join("Client.txt"));
            }
        }
    }
    c.into_iter().find(|p| p.is_file())
}

pub struct Tailer {
    pub path: PathBuf,
    offset: u64,
    started: bool,
    parser: Parser,
}

impl Tailer {
    pub fn new(path: PathBuf) -> Tailer {
        Tailer { path, offset: 0, started: false, parser: Parser::new() }
    }

    /// Último instante visto no log (segundos do relógio do log; 0 = nada lido).
    pub fn last_ts(&self) -> u64 {
        self.parser.last_ts
    }

    /// Lê o que foi acrescentado desde a última chamada e devolve as corridas fechadas.
    pub fn poll(&mut self) -> Vec<Run> {
        let Ok(meta) = std::fs::metadata(&self.path) else { return Vec::new() };
        let len = meta.len();
        let mut skip_first = false;
        if !self.started {
            self.started = true;
            self.offset = len.saturating_sub(INITIAL_WINDOW);
            skip_first = self.offset > 0;
        } else if len < self.offset {
            // Rotação ou truncamento: recomeça do início e esquece o estado.
            self.offset = 0;
            self.parser = Parser::new();
        }
        if len > self.offset {
            if let Ok(chunk) = read_range(&self.path, self.offset, len) {
                // Só linhas completas: o resto parcial fica para a próxima leitura.
                let end = chunk.iter().rposition(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0);
                let text = String::from_utf8_lossy(&chunk[..end]);
                let mut lines = text.lines();
                if skip_first {
                    lines.next();
                }
                for l in lines {
                    self.parser.feed(l);
                }
                self.offset += end as u64;
            }
        }
        let ts = self.parser.last_ts;
        self.parser.flush_stale(ts);
        self.parser.take()
    }
}

fn read_range(path: &Path, from: u64, to: u64) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::with_capacity((to - from) as usize);
    f.take(to - from).read_to_end(&mut buf)?;
    Ok(buf)
}

// ---------- armazenamento ----------

pub fn store_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("ExileCodex").join("maps.jsonl")
}

pub fn load_runs(path: &Path) -> Vec<Run> {
    let Ok(t) = std::fs::read_to_string(path) else { return Vec::new() };
    t.lines().filter_map(|l| serde_json::from_str(l.trim_start_matches('\u{feff}')).ok()).collect()
}

/// Acrescenta as corridas ainda não guardadas (chave: início + seed). Devolve quantas entraram.
pub fn append_new(path: &Path, runs: &[Run]) -> usize {
    use std::io::Write;
    if runs.is_empty() {
        return 0;
    }
    let known: HashSet<(u64, u64)> = load_runs(path).iter().map(|r| (r.start, r.seed)).collect();
    let fresh: Vec<&Run> = runs.iter().filter(|r| !known.contains(&(r.start, r.seed))).collect();
    if fresh.is_empty() {
        return 0;
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) else { return 0 };
    let mut n = 0;
    for r in fresh {
        if let Ok(s) = serde_json::to_string(r) {
            if writeln!(f, "{s}").is_ok() {
                n += 1;
            }
        }
    }
    n
}

// ---------- resumo ----------

#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// Personagem (hash) ou dia, conforme o agrupamento.
    pub key: String,
    pub runs: usize,
    pub median_secs: u64,
    pub maps_per_hour: f64,
    pub deaths: u32,
}

fn median(v: &mut [u64]) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    let m = v.len() / 2;
    if v.len() % 2 == 1 { v[m] } else { (v[m - 1] + v[m]) / 2 }
}

fn summarize(key: String, mut rs: Vec<&Run>) -> Summary {
    rs.sort_by_key(|r| r.start);
    let mut wall = 0u64;
    for (i, r) in rs.iter().enumerate() {
        wall += r.end.saturating_sub(r.start).max(r.secs);
        if let Some(n) = rs.get(i + 1) {
            wall += n.start.saturating_sub(r.end).min(GAP_CAP_SECS);
        }
    }
    let mut secs: Vec<u64> = rs.iter().map(|r| r.secs).collect();
    Summary {
        key,
        runs: rs.len(),
        median_secs: median(&mut secs),
        maps_per_hour: if wall == 0 { 0.0 } else { rs.len() as f64 * 3600.0 / wall as f64 },
        deaths: rs.iter().map(|r| r.deaths).sum(),
    }
}

/// Por personagem, usando só as últimas `last_n` corridas de cada um; `day` filtra por dia (`AAAA-MM-DD`).
/// Ordenado pelo personagem com corrida mais recente primeiro.
pub fn summary(runs: &[Run], day: Option<&str>, last_n: usize) -> Vec<Summary> {
    let mut keys: Vec<(u64, String)> = Vec::new();
    for r in runs.iter().filter(|r| day.is_none_or(|d| r.day == d)) {
        match keys.iter_mut().find(|(_, k)| *k == r.char_key) {
            Some(e) => e.0 = e.0.max(r.start),
            None => keys.push((r.start, r.char_key.clone())),
        }
    }
    keys.sort_by(|a, b| b.0.cmp(&a.0));
    keys.into_iter()
        .map(|(_, k)| {
            let mut mine: Vec<&Run> = runs.iter().filter(|r| r.char_key == k && day.is_none_or(|d| r.day == d)).collect();
            mine.sort_by_key(|r| r.start);
            let skip = mine.len().saturating_sub(last_n);
            summarize(k, mine.split_off(skip))
        })
        .collect()
}

/// Por dia (mais recente primeiro), todos os personagens juntos.
pub fn summary_by_day(runs: &[Run]) -> Vec<Summary> {
    let mut days: Vec<String> = runs.iter().map(|r| r.day.clone()).collect();
    days.sort();
    days.dedup();
    days.reverse();
    days.into_iter().map(|d| summarize(d.clone(), runs.iter().filter(|r| r.day == d).collect())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn genl(ts: &str, lvl: u32, id: &str, seed: u64) -> String {
        format!("{ts} 1000 abcdef0 [DEBUG Client 111] Generating level {lvl} area \"{id}\" with seed {seed}")
    }
    fn sys(ts: &str, text: &str) -> String {
        format!("{ts} 1000 abcdef0 [INFO Client 111] : {text}")
    }

    #[test]
    fn timestamps_and_days() {
        let a = parse_ts("2026/12/21 17:15:31 rest").unwrap();
        let b = parse_ts("2026/12/21 17:16:01 rest").unwrap();
        assert_eq!(b - a, 30);
        assert_eq!(day_of(a), "2026-12-21");
        assert_eq!(day_of(parse_ts("2024/02/29 23:59:59").unwrap()), "2024-02-29");
        assert!(parse_ts("lixo").is_none());
    }

    #[test]
    fn run_with_reentry_death_and_name() {
        let mut p = Parser::new();
        for l in [
            sys("2026/12/21 10:00:00", "Fulano (Mago) chegou ao nível 60"),
            genl("2026/12/21 10:00:05", 65, "MapHideoutX", 1),
            genl("2026/12/21 10:00:30", 79, "MapAlpha_1", 777),
            sys("2026/12/21 10:00:31", "Você entrou em Praia."),
            sys("2026/12/21 10:01:00", "Fulano morreu."),
            sys("2026/12/21 10:01:01", "Outro morreu."),
            sys("2026/12/21 10:01:02", "Você entrou no canal de bate-papo global 1 Português (Brasil)."),
            genl("2026/12/21 10:02:30", 65, "MapHideoutX", 1),
            genl("2026/12/21 10:03:30", 79, "MapAlpha_1", 777),
            genl("2026/12/21 10:04:30", 65, "G1_town", 1),
            genl("2026/12/21 10:05:00", 80, "MapBeta", 888),
        ] {
            p.feed(&l);
        }
        assert_eq!(p.out.len(), 1);
        let r = &p.out[0];
        assert_eq!((r.secs, r.level, r.seed, r.deaths), (120 + 60, 79, 777, 1));
        assert_eq!(r.name, "Praia");
        assert_eq!(r.char_key, char_key("Fulano"));
        assert_eq!(r.day, "2026-12-21");
    }

    #[test]
    fn short_runs_dropped_and_stale_closes() {
        let mut p = Parser::new();
        p.feed(&genl("2026/12/21 10:00:00", 70, "MapA", 5));
        p.feed(&genl("2026/12/21 10:00:10", 1, "G1_town", 1));
        p.feed(&genl("2026/12/21 10:30:00", 1, "G1_town", 1));
        assert!(p.out.is_empty());
        p.feed(&genl("2026/12/21 11:00:00", 70, "MapB", 6));
        p.feed(&genl("2026/12/21 11:02:00", 1, "G1_town", 1));
        p.flush_stale(parse_ts("2026/12/21 11:20:00").unwrap());
        assert_eq!(p.out.len(), 1);
        assert_eq!(p.out[0].secs, 120);
    }

    #[test]
    fn tailer_incremental_and_truncation() {
        let dir = std::env::temp_dir().join(format!("exc_maplog_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("Client.txt");
        let l = |ts: &str, id: &str, seed: u64| genl(ts, 70, id, seed) + "\n";
        std::fs::write(&f, l("2026/12/21 10:00:00", "MapA", 5)).unwrap();
        let mut t = Tailer::new(f.clone());
        assert!(t.poll().is_empty());
        let mut s = std::fs::read_to_string(&f).unwrap();
        s += &l("2026/12/21 10:02:00", "G1_town", 1);
        // linha parcial no fim não pode ser consumida
        s += "2026/12/21 10:03:00 1 a [DEBUG Client 1] Generating level 70 area \"MapB\"";
        std::fs::write(&f, &s).unwrap();
        assert!(t.poll().is_empty());
        s += " with seed 9\n";
        s += &l("2026/12/21 10:20:00", "G1_town", 1);
        std::fs::write(&f, &s).unwrap();
        let runs = t.poll();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].secs, 120);
        // truncamento: arquivo novo menor
        std::fs::write(&f, l("2026/12/22 09:00:00", "MapC", 1234)).unwrap();
        assert!(t.poll().is_empty());
        let mut s = std::fs::read_to_string(&f).unwrap();
        s += &l("2026/12/22 09:01:00", "G1_town", 1);
        std::fs::write(&f, &s).unwrap();
        t.poll();
        s += &l("2026/12/22 09:30:00", "G1_town", 1);
        std::fs::write(&f, &s).unwrap();
        let runs = t.poll();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].seed, 1234);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run(start: u64, secs: u64, c: &str, day: &str) -> Run {
        Run { start, end: start + secs, secs, area: "MapX".into(), name: "X".into(), level: 70, seed: start, deaths: 0, char_key: c.into(), day: day.into() }
    }

    #[test]
    fn summary_median_rate_and_dedupe() {
        let rs = vec![run(0, 60, "a", "d1"), run(100, 120, "a", "d1"), run(300, 90, "a", "d1"), run(0, 600, "b", "d2")];
        let s = summary(&rs, Some("d1"), 20);
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].runs, s[0].median_secs), (3, 90));
        // espera: (60+40)+(120+80)+90 = 390 s -> 3 mapas em 390 s
        assert!((s[0].maps_per_hour - 3.0 * 3600.0 / 390.0).abs() < 1e-6);
        assert_eq!(summary(&rs, None, 20).len(), 2);
        assert_eq!(summary(&rs, Some("d1"), 2)[0].runs, 2);
        assert_eq!(summary_by_day(&rs).len(), 2);

        let p = std::env::temp_dir().join(format!("exc_maps_{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&p);
        assert_eq!(append_new(&p, &rs), 4);
        assert_eq!(append_new(&p, &rs), 0);
        assert_eq!(load_runs(&p).len(), 4);
        let _ = std::fs::remove_file(&p);
    }
}

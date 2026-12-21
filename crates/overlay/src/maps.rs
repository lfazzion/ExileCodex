//! Tempo de mapas: sondador em segundo plano do `Client.txt` do jogo (somente leitura, leitura barata
//! do trecho novo a cada 2 s) e o texto do popup "Tempo de mapas". Não interage com o jogo.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use exc_core::maplog::{self, Run, Summary, Tailer};

use crate::sys::log;
use crate::view::{Line, Style};

const POLL: Duration = Duration::from_secs(2);
/// Quantas corridas por personagem entram no resumo.
const LAST_N: usize = 20;

/// Último instante do log (segundos do relógio do log): define o "hoje" do resumo.
static LAST_LOG_TS: Mutex<u64> = Mutex::new(0);

pub fn spawn(configured: Option<String>) {
    let _ = std::thread::Builder::new().name("maplog".into()).spawn(move || run(configured));
}

fn run(configured: Option<String>) {
    let Some(path) = maplog::find_client_log(configured.as_deref()) else {
        log("mapas: Client.txt não encontrado (use client_log em [overlay])");
        return;
    };
    log(&format!("mapas: lendo {}", path.display()));
    let store: PathBuf = maplog::store_path();
    let mut t = Tailer::new(path);
    loop {
        let runs = t.poll();
        if !runs.is_empty() {
            let n = maplog::append_new(&store, &runs);
            if n > 0 {
                log(&format!("mapas: {n} corrida(s) nova(s)"));
            }
        }
        if t.last_ts() > 0 {
            *LAST_LOG_TS.lock().unwrap_or_else(|e| e.into_inner()) = t.last_ts();
        }
        std::thread::sleep(POLL);
    }
}

fn mmss(s: u64) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

fn row(label: &str, s: &Summary) -> Line {
    Line {
        text: format!("{label}  {} mapas  mediana {}  {}/h  {} mortes", s.runs, mmss(s.median_secs), format!("{:.1}", s.maps_per_hour).replace('.', ","), s.deaths),
        style: Style::Value,
    }
}

/// Linhas do popup a partir das corridas guardadas. `today` = `AAAA-MM-DD`.
pub fn lines_for(runs: &[Run], today: &str) -> Vec<Line> {
    let mut out = vec![Line { text: "Tempo de mapas".into(), style: Style::Title }];
    let by_char = maplog::summary(runs, Some(today), LAST_N);
    if by_char.is_empty() {
        out.push(Line { text: "sem mapas hoje".into(), style: Style::Dim });
        let all = maplog::summary_by_day(runs);
        if let Some(d) = all.first() {
            out.push(row(&format!("último dia ({})", d.key), d));
        }
        return out;
    }
    out.push(Line { text: format!("hoje, últimas {LAST_N} por personagem"), style: Style::Dim });
    for (i, s) in by_char.iter().enumerate() {
        let hash = s.key.get(..4).unwrap_or("????");
        out.push(row(&format!("#{} ({hash})", i + 1), s));
    }
    if let Some(d) = maplog::summary_by_day(runs).into_iter().find(|d| d.key == today) {
        out.push(row("dia todo", &d));
    }
    out
}

pub fn popup_lines() -> Vec<Line> {
    let runs = maplog::load_runs(&maplog::store_path());
    let ts = *LAST_LOG_TS.lock().unwrap_or_else(|e| e.into_inner());
    let today = if ts > 0 {
        maplog::day_of(ts)
    } else {
        runs.iter().max_by_key(|r| r.start).map(|r| r.day.clone()).unwrap_or_default()
    };
    lines_for(&runs, &today)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_lists_each_character() {
        let r = |start, c: &str| Run { start, end: start + 100, secs: 100, area: "MapX".into(), name: "X".into(), level: 70, seed: start, deaths: 1, char_key: c.into(), day: "2026-12-21".into() };
        let l = lines_for(&[r(1000, "aaaa1111"), r(2000, "bbbb2222"), r(3000, "bbbb2222")], "2026-12-21");
        assert!(l[0].text.contains("Tempo de mapas"));
        assert!(l.iter().any(|x| x.text.contains("(bbbb)") && x.text.contains("2 mapas") && x.text.contains("1:40")));
        assert!(lines_for(&[], "2026-12-21")[1].text.contains("sem mapas"));
    }
}

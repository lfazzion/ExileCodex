//! Modelo local de preço no overlay: armazém da liga (alimentado por todo anúncio que o trade
//! devolve), limiares de confiança do backtest e a coleta de dados em segundo plano (opt-in).
//!
//! A coleta só roda com o interruptor da bandeja ligado (`seed = true` em `[overlay]`), usa uma
//! conexão própria, no máximo 2 buscas por minuto e 150 por 6 h, para quando o servidor passa de
//! 50% de qualquer regra e fica parada por 120 s depois de cada consulta do usuário (F2).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use exc_core::economy::now_secs;
use exc_core::item::Lang;
use exc_core::pricemodel::seed::{self, Env, Step};
use exc_core::pricemodel::{Gate, PriceStore, recompute};
use exc_core::trade::{Rates, TradeClient};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::data::{self, Data};
use crate::rare::{league_of, rates_from};
use crate::sys::log;

/// Última consulta de preço do usuário (s desde a época).
static LAST_F2: AtomicU64 = AtomicU64::new(0);
static SEED_ON: AtomicBool = AtomicBool::new(false);
/// Anúncios coletados em segundo plano nesta execução.
static SEED_ADDED: AtomicUsize = AtomicUsize::new(0);
static RECOMPUTING: AtomicBool = AtomicBool::new(false);
/// (HWND como inteiro, mensagem) para avisar a janela de que o contador mudou.
static NOTIFY: Mutex<Option<(usize, u32)>> = Mutex::new(None);

struct Slot {
    league: String,
    store: PriceStore,
    rates_key: (u64, u64, usize),
}

static STORE: Mutex<Option<Slot>> = Mutex::new(None);
static GATE: Mutex<Option<Gate>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Chamada a cada consulta de preço do usuário: a coleta espera.
pub fn note_f2() {
    LAST_F2.store(now_secs(), Ordering::SeqCst);
}

pub fn seed_on() -> bool {
    SEED_ON.load(Ordering::SeqCst)
}

pub fn set_seed(on: bool) {
    SEED_ON.store(on, Ordering::SeqCst);
}

pub fn seed_added() -> usize {
    SEED_ADDED.load(Ordering::SeqCst)
}

/// Texto da dica da bandeja para a coleta (vazio se desligada).
pub fn seed_tip() -> String {
    if !seed_on() {
        return String::new();
    }
    let paused = now_secs().saturating_sub(LAST_F2.load(Ordering::SeqCst)) < seed::F2_PAUSE_SECS && LAST_F2.load(Ordering::SeqCst) > 0;
    format!(" \u{b7} coletando: {} anúncios{}", seed_added(), if paused { " (pausado)" } else { "" })
}

fn poke_ui() {
    if let Some((h, m)) = *lock(&NOTIFY) {
        unsafe { PostMessageW(h as _, m, 0, 0) };
    }
}

/// Armazém da liga do cache de preços (abre na primeira vez; atualiza as taxas se mudaram).
pub fn store_for(d: &Data) -> Option<PriceStore> {
    let league = league_of(d).to_string();
    let rates = rates_from(d);
    let key = |r: &Option<Rates>| r.as_ref().map_or((0, 0, 0), |r| (r.exalted_per_divine.to_bits(), r.chaos_per_divine.to_bits(), r.others.len()));
    let mut g = lock(&STORE);
    if let Some(s) = g.as_mut().filter(|s| s.league == league) {
        let k = key(&rates);
        if k != s.rates_key {
            if let Some(r) = rates {
                s.store.set_rates(r);
            }
            s.rates_key = k;
        }
        return Some(s.store.clone());
    }
    match PriceStore::open(&league, rates.clone().unwrap_or_default()) {
        Ok(store) => {
            log(&format!("modelo: armazém de {league} aberto, {} anúncios", store.len()));
            *g = Some(Slot { league, store: store.clone(), rates_key: key(&rates) });
            Some(store)
        }
        Err(e) => {
            log(&format!("modelo: armazém indisponível: {e:#}"));
            None
        }
    }
}

/// Limiares em memória (lidos do disco na primeira vez).
pub fn gate(league: &str) -> Gate {
    let mut g = lock(&GATE);
    if g.as_ref().is_none_or(|x| x.league != league) {
        *g = Some(Gate::load(league));
    }
    g.clone().unwrap_or_default()
}

/// Refaz o backtest em segundo plano se passaram +500 anúncios desde o último (ou nunca foi feito).
pub fn maybe_recompute(store: &PriceStore) {
    let league = store.league();
    if !gate(&league).stale(store.len()) || RECOMPUTING.swap(true, Ordering::SeqCst) {
        return;
    }
    let store = store.clone();
    let spawned = std::thread::Builder::new().name("backtest".into()).spawn(move || {
        let t0 = std::time::Instant::now();
        let g = recompute(&store, now_secs());
        let trusted = g.classes.values().filter(|c| c.min_conf.is_some()).count();
        log(&format!("modelo: backtest em {} ms, {} anúncios, {} classes com limiar", t0.elapsed().as_millis(), g.at_records, trusted));
        *lock(&GATE) = Some(g);
        RECOMPUTING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        RECOMPUTING.store(false, Ordering::SeqCst);
    }
}

/// Na inicialização: abre o armazém e calcula os limiares em segundo plano.
pub fn spawn_startup() {
    let _ = std::thread::Builder::new().name("model-init".into()).spawn(|| {
        if let Some(s) = store_for(&data::current()) {
            maybe_recompute(&s);
        }
    });
}

/// Define a janela que recebe `msg` quando o contador da coleta muda e inicia a thread de coleta.
pub fn init(hwnd: usize, msg: u32, seed_enabled: bool) {
    *lock(&NOTIFY) = Some((hwnd, msg));
    set_seed(seed_enabled);
    spawn_startup();
    spawn_seeder();
}

struct Seeder {
    client: TradeClient,
    env: Env,
    league: String,
}

fn make_seeder(d: &Data) -> Option<Seeder> {
    let store = store_for(d)?;
    let league = league_of(d).to_string();
    let mut client = TradeClient::new(Lang::En).map_err(|e| log(&format!("coleta: cliente do trade: {e:#}"))).ok()?;
    client.set_listing_sink(Box::new(store.sink()));
    let env = Env::new(store, &league, None).map_err(|e| log(&format!("coleta: {e:#}"))).ok()?;
    Some(Seeder { client, env, league })
}

fn sleep_while_on(secs: u64) {
    for _ in 0..secs {
        std::thread::sleep(Duration::from_secs(1));
        if !seed_on() {
            return;
        }
    }
}

fn spawn_seeder() {
    let _ = std::thread::Builder::new().name("seed".into()).spawn(|| {
        let mut seeder: Option<Seeder> = None;
        loop {
            std::thread::sleep(Duration::from_secs(5));
            if !seed_on() {
                if seeder.take().is_some() {
                    log("coleta: desligada");
                    poke_ui();
                }
                continue;
            }
            let now = now_secs();
            let last = LAST_F2.load(Ordering::SeqCst);
            if last > 0 && now.saturating_sub(last) < seed::F2_PAUSE_SECS {
                continue; // o usuário consultou há pouco: a vez é dele
            }
            let d = data::current();
            if d.cache.is_none() {
                continue;
            }
            if seeder.as_ref().is_some_and(|s| s.league != league_of(&d)) {
                seeder = None;
            }
            if seeder.is_none() {
                seeder = make_seeder(&d);
                if seeder.is_none() {
                    sleep_while_on(120);
                    continue;
                }
                log("coleta: ligada");
            }
            let s = seeder.as_mut().expect("criado acima");
            // As taxas podem ter mudado (cache de preços atualizado).
            let _ = store_for(&d);
            match seed::run_step(&mut s.client, &s.env, now) {
                Ok(Step::Done { target, band, fetched, added, total }) => {
                    SEED_ADDED.fetch_add(added, Ordering::SeqCst);
                    log(&format!("coleta: {target} ({band}): {fetched} baixados, {added} novos, {total} no servidor"));
                    poke_ui();
                    maybe_recompute(&s.env.store);
                    sleep_while_on(30);
                }
                Ok(Step::Wait { secs, why }) => {
                    if secs > 60 {
                        log(&format!("coleta: esperando {secs} s ({why})"));
                    }
                    sleep_while_on(secs.clamp(5, 600));
                }
                Ok(Step::Idle) => sleep_while_on(300),
                Err(e) => {
                    log(&format!("coleta: {e:#}"));
                    sleep_while_on(300);
                }
            }
        }
    });
}

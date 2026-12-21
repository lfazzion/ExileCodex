//! Dados em memória (cache de preços + nomes pt) e a thread que os mantém frescos.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use exc_core::economy::{PriceCache, default_cache_path, now_secs};
use exc_core::names::{NameMap, default_names_path};

use crate::sys::log;
use crate::view::STALE_SECS;

/// Tradução de nomes só muda com patch do jogo: revalida a cada 7 dias (igual à CLI).
const NAMES_MAX_AGE_SECS: u64 = 7 * 24 * 3600;
const RETRY_AFTER: Duration = Duration::from_secs(300);

#[derive(Clone, Default)]
pub struct Data {
    pub cache: Option<Arc<PriceCache>>,
    pub names: Option<Arc<NameMap>>,
}

static DATA: Mutex<Option<Data>> = Mutex::new(None);

/// Instantâneo barato (dois Arc clonados) para a thread que for consultar.
pub fn current() -> Data {
    DATA.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
}

fn publish(d: Data) {
    if let Ok(mut g) = DATA.lock() {
        *g = Some(d);
    }
}

/// Carrega o que já está em disco (~14 ms), sem rede.
pub fn load_from_disk() {
    let cache = PriceCache::load(&default_cache_path()).ok().map(Arc::new);
    let names = NameMap::load(&default_names_path("pt")).ok().map(Arc::new);
    publish(Data { cache, names });
}

/// Uma passada: atualiza o que estiver velho ou ausente. Devolve quanto esperar até a próxima.
fn refresh_once(force: bool) -> Duration {
    let mut d = current();
    let now = now_secs();
    let mut failed = false;

    let cache_age = d.cache.as_ref().map(|c| now.saturating_sub(c.fetched_at));
    if force || cache_age.is_none_or(|a| a > STALE_SECS) {
        match PriceCache::sync(None) {
            Ok((c, rep)) => {
                if let Err(e) = c.save(&default_cache_path()) {
                    log(&format!("salvar preços: {e:#}"));
                }
                for (t, e) in &rep.failed {
                    log(&format!("sync {t}: {e}"));
                }
                log(&format!("preços: {} em {} ms ({})", rep.entries, rep.elapsed_ms, rep.league));
                d.cache = Some(Arc::new(c));
                publish(d.clone());
            }
            Err(e) => {
                log(&format!("sync de preços falhou: {e:#}"));
                failed = true;
            }
        }
    }

    let names_stale = d.names.as_ref().is_none_or(|m| now.saturating_sub(m.fetched_at) > NAMES_MAX_AGE_SECS);
    if names_stale {
        match NameMap::build("pt") {
            Ok(m) => {
                if let Err(e) = m.save(&default_names_path("pt")) {
                    log(&format!("salvar nomes: {e:#}"));
                }
                log(&format!("nomes pt: {}", m.len()));
                d.names = Some(Arc::new(m));
                publish(d.clone());
            }
            Err(e) => {
                log(&format!("nomes pt falharam: {e:#}"));
                failed = true;
            }
        }
    }

    if failed {
        return RETRY_AFTER;
    }
    // Reavalia quando o cache vencer, no máximo de hora em hora.
    let age = d.cache.as_ref().map_or(0, |c| now_secs().saturating_sub(c.fetched_at));
    Duration::from_secs((STALE_SECS + 5).saturating_sub(age).clamp(60, STALE_SECS))
}

/// Thread de fundo: primeira passada imediata, depois periódica.
pub fn spawn_refresher() {
    let _ = std::thread::Builder::new().name("refresh".into()).spawn(|| {
        loop {
            let wait = refresh_once(false);
            std::thread::sleep(wait);
        }
    });
}

/// Atualização manual (menu da bandeja): preços na hora, em thread própria.
pub fn refresh_now() {
    let _ = std::thread::Builder::new().name("refresh-now".into()).spawn(|| {
        log("atualização manual de preços");
        refresh_once(true);
    });
}

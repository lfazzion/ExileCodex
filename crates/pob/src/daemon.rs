//! Daemon do PoB: um processo em segundo plano mantém o PoB aberto e atende pedidos por um
//! pipe nomeado do Windows (`\\.\pipe\exilecodex-pob`), uma linha JSON por pedido e por resposta.
//!
//! Pipe nomeado (e não TCP) porque não abre porta de rede, o Windows já o isola por sessão
//! (`PIPE_REJECT_REMOTE_CLIENTS`) e a própria existência do pipe dá a instância única.
//!
//! Pedido:  `{"v":"<carimbo do exe>","req":{...}}`   Resposta: `{"ok":...}` | `{"err":"..."}` | `{"stale":true}`.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::install;
use crate::service::{Req, Service, decode_reply};

pub const PIPE: &str = r"\\.\pipe\exilecodex-pob";
/// O daemon sai depois deste tempo sem pedidos.
pub const IDLE: Duration = Duration::from_secs(15 * 60);

/// `EXC_POB_IDLE_SECS` encurta a espera (testes).
fn idle() -> Duration {
    std::env::var("EXC_POB_IDLE_SECS").ok().and_then(|s| s.parse().ok()).map(Duration::from_secs).unwrap_or(IDLE)
}
/// Espera máxima pelo pipe depois de iniciar o daemon.
const START_WAIT: Duration = Duration::from_secs(5);
/// Um pedido que passa disto é abandonado (o chamador cai para o modo em processo).
const REPLY_TIMEOUT: Duration = Duration::from_secs(180);

/// Falha ao falar com o daemon.
#[derive(Debug)]
pub enum CallError {
    /// Pipe, spawn, versão ou protocolo: o chamador usa o modo em processo.
    Transport(anyhow::Error),
    /// O daemon atendeu e o pedido falhou (build inválida, nó inexistente...).
    Remote(anyhow::Error),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Transport(e) | CallError::Remote(e) => write!(f, "{e:#}"),
        }
    }
}

/// Carimbo do executável (tamanho + data): daemon de outra versão do `exc` é trocado.
pub fn exe_stamp(path: &Path) -> Result<String> {
    let m = std::fs::metadata(path)?;
    let t = m.modified()?.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    Ok(format!("{:x}-{:x}", m.len(), t))
}

fn own_stamp() -> Result<String> {
    exe_stamp(&std::env::current_exe()?)
}

#[cfg(windows)]
mod sys {
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    const ERROR_PIPE_CONNECTED: i32 = 535;
    pub const ERROR_PIPE_BUSY: i32 = 231;

    /// Cria uma instância do pipe. `first` falha se já existir outra: é a trava de instância única.
    pub fn create(first: bool) -> io::Result<File> {
        let name: Vec<u16> = super::PIPE.encode_utf16().chain(std::iter::once(0)).collect();
        let mut open = PIPE_ACCESS_DUPLEX;
        if first {
            open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // Atributos de segurança padrão: só o usuário (e administradores) escrevem no pipe.
        let h = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                open,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                1 << 16,
                1 << 16,
                0,
                null(),
            )
        };
        if h == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_handle(h as _) }) }
    }

    /// Espera um cliente na instância.
    pub fn accept(f: &File) -> io::Result<()> {
        let ok = unsafe { ConnectNamedPipe(f.as_raw_handle() as _, null_mut()) };
        if ok != 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED) { Ok(()) } else { Err(e) }
    }

    pub fn open_client() -> io::Result<File> {
        std::fs::OpenOptions::new().read(true).write(true).open(super::PIPE)
    }
}

#[cfg(not(windows))]
mod sys {
    use std::fs::File;
    use std::io;
    pub const ERROR_PIPE_BUSY: i32 = 231;
    pub fn create(_: bool) -> io::Result<File> {
        Err(io::Error::other("daemon só existe no Windows"))
    }
    pub fn accept(_: &File) -> io::Result<()> {
        Err(io::Error::other("daemon só existe no Windows"))
    }
    pub fn open_client() -> io::Result<File> {
        Err(io::Error::from(io::ErrorKind::NotFound))
    }
}

// ---------------------------------------------------------------------------------------------
// Servidor

/// Roda o daemon até ficar ocioso ou receber `stop`. `stamp`: carimbo que os clientes devem apresentar.
/// O pipe é criado antes de abrir o PoB (~1,5 s): quem chegar cedo só espera a resposta.
pub fn serve(stamp: Option<String>, pob_dir: &Path) -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;

    let stamp = match stamp {
        Some(s) => s,
        None => own_stamp()?,
    };
    let first = sys::create(true).context("já existe um daemon (ou o pipe não pôde ser criado)")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut inst = first;
        loop {
            if sys::accept(&inst).is_err() {
                // Falha ao esperar cliente: troca a instância.
                match sys::create(false) {
                    Ok(n) => inst = n,
                    Err(_) => return,
                }
                continue;
            }
            // A próxima instância nasce antes de entregar esta, para não deixar o pipe sem ouvinte.
            let next = sys::create(false);
            if tx.send(inst).is_err() {
                return;
            }
            match next {
                Ok(n) => inst = n,
                Err(_) => return,
            }
        }
    });

    let mut svc = Service::open(pob_dir)?;
    let started = std::time::Instant::now();
    let mut pending: Option<std::fs::File> = None;
    loop {
        let mut conn = match pending.take() {
            Some(c) => c,
            None => match rx.recv_timeout(idle()) {
                Ok(c) => c,
                Err(_) => break,
            },
        };
        let mut line = String::new();
        if BufReader::new(&conn).read_line(&mut line).unwrap_or(0) == 0 {
            continue;
        }
        let (reply, stop) = match serde_json::from_str::<Value>(&line) {
            Err(e) => (json!({"err": format!("pedido inválido: {e}")}), false),
            Ok(v) if v.get("v").and_then(Value::as_str) != Some(stamp.as_str()) => (json!({"stale": true}), true),
            Ok(v) => match v.get("req").map(|r| serde_json::from_value::<Req>(r.clone())) {
                None => (json!({"err": "pedido sem req"}), false),
                Some(Err(e)) => (json!({"err": format!("pedido inválido: {e}")}), false),
                Some(Ok(Req::Ping)) => (json!({"ok": {"pid": std::process::id(), "stamp": stamp, "up_secs": started.elapsed().as_secs()}}), false),
                Some(Ok(req)) => {
                    let stop = matches!(req, Req::Stop);
                    match svc.handle(&req) {
                        Ok(v) => (json!({"ok": v}), stop),
                        Err(e) => (json!({"err": format!("{e:#}")}), false),
                    }
                }
            },
        };
        let mut out = reply.to_string();
        out.push('\n');
        let _ = conn.write_all(out.as_bytes()).and_then(|_| conn.flush());
        drop(conn);
        if stop {
            break;
        }
        svc.refresh();
        match rx.try_recv() {
            Ok(c) => pending = Some(c),
            Err(_) => svc.collect_garbage(),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Cliente

/// Abre o pipe; `Ok(None)` se não há daemon. PIPE_BUSY (todas as instâncias ocupadas) tenta de novo.
fn connect() -> Result<Option<std::fs::File>> {
    let t = std::time::Instant::now();
    loop {
        match sys::open_client() {
            Ok(f) => return Ok(Some(f)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.raw_os_error() == Some(sys::ERROR_PIPE_BUSY) && t.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Inicia o daemon em segundo plano (sem janela, desligado do console do chamador). Roda de uma
/// cópia do executável: assim `cargo build` ainda consegue substituir o `exc.exe`.
#[cfg(not(windows))]
fn spawn_daemon() -> Result<()> {
    bail!("daemon só existe no Windows")
}

#[cfg(windows)]
fn spawn_daemon() -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const DETACHED_PROCESS: u32 = 0x8;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

    let me = std::env::current_exe()?;
    let stamp = exe_stamp(&me)?;
    let dir = install::data_root().join("daemon");
    std::fs::create_dir_all(&dir)?;
    let name = format!("exc-pob-{stamp}.exe");
    let copy = dir.join(&name);
    if !copy.exists() {
        let tmp = dir.join(format!("tmp-{}.exe", std::process::id()));
        std::fs::copy(&me, &tmp)?;
        if std::fs::rename(&tmp, &copy).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    // Cópias de versões antigas (as em uso não saem; fica para a próxima).
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n != name && (n.starts_with("exc-pob-") || n.starts_with("tmp-")) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let go = |flags: u32| {
        Command::new(&copy)
            .args(["build", "serve", "--stamp", &stamp])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    // Sair do job do chamador evita que ele mate o daemon ao terminar; nem todo job permite.
    go(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| go(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP))
        .context("não consegui iniciar o daemon")?;
    Ok(())
}

fn connect_or_start(auto_start: bool) -> Result<std::fs::File> {
    if let Some(f) = connect()? {
        return Ok(f);
    }
    if !auto_start {
        bail!("daemon não está rodando");
    }
    spawn_daemon()?;
    let t = std::time::Instant::now();
    while t.elapsed() < START_WAIT {
        if let Some(f) = connect()? {
            return Ok(f);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    bail!("o daemon não abriu o pipe em {}s", START_WAIT.as_secs())
}

/// Um pedido e sua resposta (linha), com limite de tempo.
fn round_trip(mut f: std::fs::File, line: String) -> Result<String> {
    use std::io::{BufRead, BufReader, Write};
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = (|| -> std::io::Result<String> {
            f.write_all(line.as_bytes())?;
            f.flush()?;
            let mut out = String::new();
            let n = BufReader::new(f).read_line(&mut out)?;
            if n == 0 { Err(std::io::ErrorKind::UnexpectedEof.into()) } else { Ok(out) }
        })();
        let _ = tx.send(r);
    });
    match rx.recv_timeout(REPLY_TIMEOUT) {
        Ok(r) => r.map_err(|e| anyhow!("falha no pipe: {e}")),
        Err(_) => bail!("o daemon não respondeu em {}s", REPLY_TIMEOUT.as_secs()),
    }
}

/// Envia o pedido ao daemon, iniciando-o se preciso (`auto_start`). Substitui um daemon de outra versão.
pub fn call(req: &Req, auto_start: bool) -> std::result::Result<Value, CallError> {
    let t = CallError::Transport;
    let stamp = own_stamp().map_err(t)?;
    let mut line = serde_json::to_string(&json!({"v": stamp, "req": req})).map_err(|e| CallError::Transport(e.into()))?;
    line.push('\n');
    let mut retried = false;
    loop {
        let f = connect_or_start(auto_start).map_err(CallError::Transport)?;
        let reply = round_trip(f, line.clone()).map_err(CallError::Transport)?;
        if serde_json::from_str::<Value>(&reply).ok().and_then(|v| v.get("stale").cloned()).is_some() {
            // Daemon de outra versão: ele sai; espera o pipe sumir e começa um novo.
            if retried || !auto_start {
                return Err(CallError::Transport(anyhow!("daemon de outra versão")));
            }
            retried = true;
            let w = std::time::Instant::now();
            while w.elapsed() < Duration::from_secs(3) && matches!(connect(), Ok(Some(_))) {
                std::thread::sleep(Duration::from_millis(30));
            }
            continue;
        }
        return decode_reply(&reply).map_err(CallError::Remote);
    }
}

/// Pede ao daemon que saia. `Ok(false)` = não estava rodando.
pub fn stop() -> Result<bool> {
    let was = match call(&Req::Stop, false) {
        Ok(_) => true,
        // Versão diferente: ele sai do mesmo jeito.
        Err(CallError::Transport(e)) if e.to_string().contains("outra versão") => true,
        // Já estava saindo (parada concorrente ou ociosidade).
        Err(CallError::Transport(e)) if e.to_string().contains("não está rodando") || e.to_string().contains("falha no pipe") => false,
        Err(e) => return Err(anyhow!("{e}")),
    };
    // Quem chamar logo depois não deve encontrar o daemon agonizando.
    let w = std::time::Instant::now();
    while w.elapsed() < Duration::from_secs(3) && matches!(connect(), Ok(Some(_))) {
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(was)
}

/// Informações do daemon (pid, tempo ligado), se estiver rodando. Não inicia nada.
pub fn status() -> Result<Option<Value>> {
    match call(&Req::Ping, false) {
        Ok(v) => Ok(Some(v)),
        Err(CallError::Transport(e)) if e.to_string().contains("não está rodando") || e.to_string().contains("falha no pipe") => Ok(None),
        Err(e) => Err(anyhow!("{e}")),
    }
}

//! Configuração do overlay: seção `[overlay]` de `%LOCALAPPDATA%\ExileCodex\config.toml`.
//!
//! Parser mínimo escrito à mão (só `chave = "valor"` dentro de `[overlay]`, comentários com `#`):
//! sem crate de TOML para manter o binário pequeno. Outras seções e chaves do arquivo
//! (como `poesessid`, lido pelo núcleo) são ignoradas e nunca reescritas.

use std::path::PathBuf;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// Tecla global: modificadores de `RegisterHotKey` + código virtual + texto para exibir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub mods: u32,
    pub vk: u32,
    pub label: String,
}

pub const M_ALT: u32 = 1;
pub const M_SHIFT: u32 = 2;
pub const M_CTRL: u32 = 4;

/// Clique do meio com modificadores (máscara de `M_*`; correspondência exata).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mouse {
    pub mods: u32,
}

impl Mouse {
    pub fn label(self) -> String {
        let mut s = String::new();
        for (bit, n) in [(M_CTRL, "Ctrl+"), (M_ALT, "Alt+"), (M_SHIFT, "Shift+")] {
            if self.mods & bit != 0 {
                s.push_str(n);
            }
        }
        s.push_str("clique do meio");
        s
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub price_key: Option<Key>,
    pub history_key: Option<Key>,
    pub price_mouse: Option<Mouse>,
    pub history_mouse: Option<Mouse>,
    /// Coleta de dados de preço em segundo plano (desligada por padrão; também pela bandeja).
    pub seed: bool,
    /// Caminho do `Client.txt` do jogo (ou da pasta `logs`); vazio = procura nas instalações usuais.
    pub client_log: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            price_key: parse_key("F2"),
            history_key: parse_key("F3"),
            price_mouse: parse_mouse("alt+middle"),
            history_mouse: parse_mouse("shift+middle"),
            seed: false,
            client_log: None,
        }
    }
}

const DEFAULT_FILE: &str = "\
# Configuração do ExileCodex. Reinicie o overlay depois de editar.
# Outras chaves deste arquivo (como poesessid) não são tocadas pelo overlay.

[overlay]
# Atalhos de teclado (só valem com o jogo em primeiro plano). Texto vazio desliga.
# Exemplos: \"F2\", \"F6\", \"ctrl+F2\", \"alt+Q\". F1 a F24, letras, números, Insert, Delete, Home, End, PageUp, PageDown.
price_key = \"F2\"    # preço do item sob o mouse
history_key = \"F3\"  # mostra/esconde a lista do histórico de preços (não copia nada do jogo)

# Clique do meio com modificador (alt, shift ou ctrl; combine com +). Texto vazio desliga.
# O clique é engolido, o jogo não vê o clique do meio.
price_mouse = \"alt+middle\"
history_mouse = \"shift+middle\"

# Coleta de dados de preço em segundo plano (liga/desliga também pela bandeja). Faz poucas buscas no
# trade (no máximo 2 por minuto e 150 a cada 6 h, e para quando o servidor se aproxima do limite)
# para treinar o modelo local de preço. Pausa por 2 minutos depois de cada consulta sua.
seed = false

# Tempo de mapas: o overlay lê (somente leitura) o Client.txt do jogo. Fora da instalação padrão da
# Steam, informe o caminho do Client.txt ou da pasta logs (barras normais funcionam).
# client_log = \"C:/Program Files (x86)/Steam/steamapps/common/Path of Exile 2/logs/Client.txt\"
";

pub fn config_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    base.join("ExileCodex").join("config.toml")
}

/// Carrega a configuração; se o arquivo não existe, cria com os padrões comentados.
pub fn load() -> Config {
    let p = config_path();
    match std::fs::read_to_string(&p) {
        Ok(t) => parse_config(&t),
        Err(_) => {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(&p, DEFAULT_FILE);
            Config::default()
        }
    }
}

/// Texto do arquivo com `seed = on` dentro de `[overlay]`: troca a linha existente ou a insere logo
/// depois do cabeçalho (cria a seção se faltar). O resto do arquivo fica como está.
pub fn with_seed(text: &str, on: bool) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let new_line = format!("seed = {on}");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let header = lines.iter().position(|l| l.trim().trim_start_matches('\u{feff}').split('#').next().unwrap_or("").trim().eq_ignore_ascii_case("[overlay]"));
    match header {
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("[overlay]".into());
            lines.push(new_line);
        }
        Some(h) => {
            let end = lines.iter().skip(h + 1).position(|l| l.trim_start().starts_with('[')).map_or(lines.len(), |p| h + 1 + p);
            match (h + 1..end).find(|&i| lines[i].split_once('=').is_some_and(|(k, _)| k.trim() == "seed") && !lines[i].trim_start().starts_with('#')) {
                Some(i) => lines[i] = new_line,
                None => lines.insert(h + 1, new_line),
            }
        }
    }
    let mut out = lines.join(nl);
    out.push_str(nl);
    out
}

/// Grava `seed` no config.toml (cria o arquivo com os padrões se não existir).
pub fn save_seed(on: bool) -> std::io::Result<()> {
    let p = config_path();
    let cur = std::fs::read_to_string(&p).unwrap_or_else(|_| DEFAULT_FILE.to_string());
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&p, with_seed(&cur, on))
}

/// Valor entre aspas (aceita comentário depois) ou sem aspas até o `#`.
fn value_of(v: &str) -> String {
    let v = v.trim();
    if let Some(r) = v.strip_prefix('"') {
        return r.split('"').next().unwrap_or("").trim().to_string();
    }
    v.split('#').next().unwrap_or("").trim().trim_matches('\'').trim().to_string()
}

/// Lê a seção `[overlay]`. Chave ausente = padrão; texto vazio = desligado; texto inválido = padrão
/// (o aviso vai para o log do chamador via `Config::problems`).
pub fn parse_config(text: &str) -> Config {
    let mut c = Config::default();
    let mut in_overlay = false;
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_overlay = line.split('#').next().unwrap_or("").trim().eq_ignore_ascii_case("[overlay]");
            continue;
        }
        if !in_overlay {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = value_of(v);
        match k.trim() {
            "price_key" => c.price_key = key_or(&v, c.price_key.take()),
            "history_key" => c.history_key = key_or(&v, c.history_key.take()),
            "price_mouse" => c.price_mouse = mouse_or(&v, c.price_mouse.take()),
            "history_mouse" => c.history_mouse = mouse_or(&v, c.history_mouse.take()),
            "client_log" => c.client_log = Some(v.clone()).filter(|x| !x.is_empty()),
            "seed" => c.seed = matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "sim" | "on"),
            _ => {}
        }
    }
    c
}

fn key_or(v: &str, fallback: Option<Key>) -> Option<Key> {
    if v.is_empty() {
        None
    } else {
        parse_key(v).or(fallback)
    }
}

fn mouse_or(v: &str, fallback: Option<Mouse>) -> Option<Mouse> {
    if v.is_empty() {
        None
    } else {
        parse_mouse(v).or(fallback)
    }
}

fn vk_of(name: &str) -> Option<(u32, String)> {
    let n = name.trim();
    let u = n.to_ascii_uppercase();
    if let Some(num) = u.strip_prefix('F').and_then(|r| r.parse::<u32>().ok()) {
        if (1..=24).contains(&num) {
            return Some((VK_F1 as u32 + num - 1, format!("F{num}")));
        }
    }
    if u.len() == 1 {
        let c = u.as_bytes()[0];
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            return Some((c as u32, u));
        }
    }
    let (vk, lab) = match u.as_str() {
        "INSERT" => (VK_INSERT, "Insert"),
        "DELETE" => (VK_DELETE, "Delete"),
        "HOME" => (VK_HOME, "Home"),
        "END" => (VK_END, "End"),
        "PAGEUP" => (VK_PRIOR, "PageUp"),
        "PAGEDOWN" => (VK_NEXT, "PageDown"),
        _ => return None,
    };
    Some((vk as u32, lab.to_string()))
}

fn mod_bit(w: &str) -> Option<u32> {
    match w.trim().to_ascii_lowercase().as_str() {
        "alt" => Some(M_ALT),
        "shift" => Some(M_SHIFT),
        "ctrl" | "control" => Some(M_CTRL),
        _ => None,
    }
}

/// `"F2"`, `"ctrl+F2"`, `"alt+Q"`...
pub fn parse_key(s: &str) -> Option<Key> {
    let parts: Vec<&str> = s.split('+').collect();
    let (last, mods) = parts.split_last()?;
    let mut bits = 0u32;
    let mut label = String::new();
    for m in mods {
        let b = mod_bit(m)?;
        bits |= b;
    }
    for (b, n) in [(M_CTRL, "Ctrl+"), (M_ALT, "Alt+"), (M_SHIFT, "Shift+")] {
        if bits & b != 0 {
            label.push_str(n);
        }
    }
    let (vk, name) = vk_of(last)?;
    label.push_str(&name);
    let mut hk = 0u32;
    if bits & M_ALT != 0 {
        hk |= MOD_ALT;
    }
    if bits & M_SHIFT != 0 {
        hk |= MOD_SHIFT;
    }
    if bits & M_CTRL != 0 {
        hk |= MOD_CONTROL;
    }
    Some(Key { mods: hk, vk, label })
}

/// `"alt+middle"`, `"shift+middle"`, `"ctrl+alt+middle"`. Exige ao menos um modificador
/// (o clique do meio puro é usado pelo jogo).
pub fn parse_mouse(s: &str) -> Option<Mouse> {
    let parts: Vec<&str> = s.split('+').collect();
    let (last, mods) = parts.split_last()?;
    if !matches!(last.trim().to_ascii_lowercase().as_str(), "middle" | "mid" | "meio") {
        return None;
    }
    let mut bits = 0u32;
    for m in mods {
        bits |= mod_bit(m)?;
    }
    (bits != 0).then_some(Mouse { mods: bits })
}

/// "F2 / Alt+clique do meio", ou só um deles, ou "desligado".
pub fn describe(k: &Option<Key>, m: &Option<Mouse>) -> String {
    match (k, m) {
        (Some(k), Some(m)) => format!("{} / {}", k.label, m.label()),
        (Some(k), None) => k.label.clone(),
        (None, Some(m)) => m.label(),
        (None, None) => "desligado".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let c = Config::default();
        assert_eq!(c.price_key.as_ref().unwrap().vk, VK_F2 as u32);
        assert_eq!(c.history_key.as_ref().unwrap().label, "F3");
        assert_eq!(c.price_mouse, Some(Mouse { mods: M_ALT }));
        assert_eq!(c.history_mouse, Some(Mouse { mods: M_SHIFT }));
        assert_eq!(c.price_mouse.unwrap().label(), "Alt+clique do meio");
    }

    #[test]
    fn default_file_parses_to_defaults() {
        assert_eq!(parse_config(DEFAULT_FILE), Config::default());
    }

    #[test]
    fn overrides_disable_and_invalid() {
        let t = "poesessid = \"abc\"\n[outra]\nprice_key = \"F9\"\n[overlay]\nprice_key = \"ctrl+F6\" # comentário\nhistory_key = \"banana\"\nlist_key = \"x\"\nprice_mouse = \"\"\nhistory_mouse = \"ctrl+alt+middle\"\n";
        let c = parse_config(t);
        let k = c.price_key.unwrap();
        assert_eq!((k.mods, k.vk, k.label.as_str()), (MOD_CONTROL, VK_F6 as u32, "Ctrl+F6"));
        assert_eq!(c.history_key.unwrap().label, "F3"); // inválido: mantém o padrão
        assert_eq!(c.price_mouse, None);
        assert_eq!(c.history_mouse, Some(Mouse { mods: M_CTRL | M_ALT }));
    }

    #[test]
    fn seed_default_parse_and_rewrite() {
        assert!(!Config::default().seed);
        assert!(parse_config("[overlay]\nseed = true # coleta\n").seed);
        assert!(!parse_config("[overlay]\nseed = \"false\"\n").seed);
        assert!(!parse_config("[outra]\nseed = true\n").seed);
        // Reescrita: troca a linha, preserva o resto e o fim de linha.
        let t = "poesessid = \"abc\"\r\n[overlay]\r\nprice_key = \"F2\"\r\nseed = false\r\n[outra]\r\nseed = x\r\n";
        let o = with_seed(t, true);
        assert_eq!(o, "poesessid = \"abc\"\r\n[overlay]\r\nprice_key = \"F2\"\r\nseed = true\r\n[outra]\r\nseed = x\r\n");
        assert!(parse_config(&o).seed);
        // Sem a linha: insere sob o cabeçalho; sem a seção: cria.
        assert_eq!(with_seed("[overlay]\nprice_key = \"F2\"\n", true), "[overlay]\nseed = true\nprice_key = \"F2\"\n");
        assert_eq!(with_seed("poesessid = \"a\"\n", true), "poesessid = \"a\"\n\n[overlay]\nseed = true\n");
        assert!(!parse_config(&with_seed(DEFAULT_FILE, false)).seed);
        assert!(parse_config(&with_seed(DEFAULT_FILE, true)).seed);
    }

    #[test]
    fn describe_labels() {
        let c = Config::default();
        assert_eq!(describe(&c.price_key, &c.price_mouse), "F2 / Alt+clique do meio");
        assert_eq!(describe(&None, &None), "desligado");
    }

    #[test]
    fn parsers() {
        assert_eq!(parse_key("a").unwrap().vk, 0x41);
        assert_eq!(parse_key("PageUp").unwrap().label, "PageUp");
        assert!(parse_key("F25").is_none());
        assert!(parse_key("foo+F2").is_none());
        assert!(parse_mouse("middle").is_none());
        assert!(parse_mouse("alt+left").is_none());
        assert_eq!(parse_mouse("Shift+Middle"), Some(Mouse { mods: M_SHIFT }));
    }
}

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
}

impl Default for Config {
    fn default() -> Self {
        Config {
            price_key: parse_key("F2"),
            history_key: parse_key("F3"),
            price_mouse: parse_mouse("alt+middle"),
            history_mouse: parse_mouse("shift+middle"),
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

//! Código de build do PoB: base64url (+ -> -, / -> _) de zlib(XML).
//! miniz_oxide: zlib em Rust puro (sem C, sem alocar além do buffer), já exigido pelo Inflate/Deflate do PoB.

pub fn zlib_decompress(data: &[u8]) -> Option<Vec<u8>> {
    // O Inflate do SimpleGraphic aceita zlib ou gzip; tenta zlib e depois raw.
    miniz_oxide::inflate::decompress_to_vec_zlib(data)
        .ok()
        .or_else(|| miniz_oxide::inflate::decompress_to_vec(data).ok())
}

pub fn zlib_compress(data: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(data, 6)
}

const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn b64url_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 4 / 3 + 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(ALPHA[(n >> 18) as usize & 63] as char);
        out.push(ALPHA[(n >> 12) as usize & 63] as char);
        if c.len() > 1 {
            out.push(ALPHA[(n >> 6) as usize & 63] as char);
        }
        if c.len() > 2 {
            out.push(ALPHA[n as usize & 63] as char);
        }
    }
    out
}

/// Aceita base64 padrão ou url-safe, com ou sem `=`, ignorando espaços.
pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' | b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Código de build (pobb.in/pastebin) -> XML.
pub fn code_to_xml(code: &str) -> Option<String> {
    let raw = b64_decode(code.trim())?;
    String::from_utf8(zlib_decompress(&raw)?).ok()
}

/// XML -> código de build importável no PoB.
pub fn xml_to_code(xml: &str) -> String {
    b64url_encode(&zlib_compress(xml.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let xml = "<PathOfBuilding2><Build level=\"1\"/></PathOfBuilding2>".repeat(20);
        let code = xml_to_code(&xml);
        assert!(!code.contains('+') && !code.contains('/') && !code.contains('='));
        assert_eq!(code_to_xml(&code).unwrap(), xml);
        for n in 0..8 {
            let d: Vec<u8> = (0..n as u8).collect();
            assert_eq!(b64_decode(&b64url_encode(&d)).unwrap(), d);
        }
    }
}

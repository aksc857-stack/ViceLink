// SPDX-License-Identifier: GPL-3.0-or-later
//! Server-list listing rules (0.20.0) shared by the Rust list service (`master/`), the dedicated
//! server's heartbeat and the mod. `cloud/src/index.js` mirrors every rule and message here.
//!
//! Only headers of an icon are read (magic bytes, size, end marker); pixels are never decoded.

/// Most players a listing may announce.
pub const MAX_LIST_PLAYERS: u16 = 200;
/// Longest `description`, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 200;
/// Most tags per server.
pub const MAX_TAGS: usize = 5;
/// The only tags a listing may carry.
pub const TAGS: [&str; 10] = [
    "roleplay", "coop", "pvp", "freeroam", "racing", "drift", "duel", "chill", "hardcore", "events",
];
/// Most mods a server may list.
pub const MAX_MODS: usize = 20;
/// Longest mod name, in characters.
pub const MAX_MOD_NAME_CHARS: usize = 40;
/// Longest mod version (printable ASCII, no spaces).
pub const MAX_MOD_VERSION_CHARS: usize = 16;
/// Longest `website` or mod `url`.
pub const MAX_URL_LEN: usize = 200;
/// Where a mod's public page must be.
pub const MOD_HOSTS: [&str; 2] = ["github.com", "git.gtahub.st"];
/// Largest `uptime_s` accepted (10 years).
pub const MAX_UPTIME_S: u64 = 10 * 365 * 86_400;
/// Largest icon file.
pub const ICON_MAX_BYTES: usize = 64 * 1024;
/// Largest icon width or height in pixels.
pub const ICON_MAX_SIDE: u32 = 256;

/// Control characters and invisible bidi / zero-width marks (the list service refuses them).
pub fn has_disallowed_char(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
    })
}

/// `None` for an empty description.
pub fn validate_description(raw: &str) -> Result<Option<String>, String> {
    if has_disallowed_char(raw) {
        return Err("description contains non-printable or control characters".into());
    }
    let t = raw.trim();
    if t.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(format!("description must be at most {MAX_DESCRIPTION_CHARS} characters"));
    }
    Ok((!t.is_empty()).then(|| t.to_owned()))
}

/// Lower-cased, duplicates dropped, order kept.
pub fn validate_tags<S: AsRef<str>>(raw: &[S]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for t in raw {
        let t = t.as_ref().trim().to_ascii_lowercase();
        if !TAGS.contains(&t.as_str()) {
            return Err(format!("tags must be from: {}", TAGS.join(", ")));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.len() > MAX_TAGS {
        return Err(format!("tags: at most {MAX_TAGS}"));
    }
    Ok(out)
}

/// A plain `https://host/path` address: no user name, no port, no IP host, printable ASCII only.
/// `hosts` empty = any host, else the host must be one of them exactly.
pub fn validate_https_url(field: &str, raw: &str, hosts: &[&str]) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_URL_LEN {
        return Err(format!("{field} must be 1 to {MAX_URL_LEN} characters"));
    }
    let plain = |b: u8| b.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&b);
    let Some(rest) = t.strip_prefix("https://").filter(|_| t.bytes().all(plain)) else {
        return Err(format!("{field} must be a plain https:// address"));
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    if host.contains(['@', ':']) {
        return Err(format!("{field} must not contain a user name or port"));
    }
    let host = host.to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if host.len() > 253 || labels.len() < 2 || !labels.iter().all(label_ok) || labels[labels.len() - 1].bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{field} must use a domain name"));
    }
    if !hosts.is_empty() && !hosts.contains(&host.as_str()) {
        return Err(format!("{field} host must be {}", hosts.join(" or ")));
    }
    Ok(format!("https://{host}{path}"))
}

/// One mod a server asks players to have: its public page and the file's SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModInfo {
    pub name: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
}

pub fn validate_mod(name: &str, version: &str, url: &str, sha256: &str) -> Result<ModInfo, String> {
    let n = name.trim();
    if has_disallowed_char(name) || n.is_empty() || n.chars().count() > MAX_MOD_NAME_CHARS {
        return Err(format!("mod name must be 1 to {MAX_MOD_NAME_CHARS} printable characters"));
    }
    let v = version.trim();
    if v.is_empty() || v.len() > MAX_MOD_VERSION_CHARS || !v.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!("mod version must be 1 to {MAX_MOD_VERSION_CHARS} printable ASCII characters"));
    }
    let url = validate_https_url("mod url", url, &MOD_HOSTS)?;
    let h = sha256.trim();
    if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("mod sha256 must be 64 hex characters".into());
    }
    Ok(ModInfo { name: n.to_owned(), version: v.to_owned(), url, sha256: h.to_ascii_lowercase() })
}

/// Icon file type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconKind {
    Png,
    Gif,
}

impl IconKind {
    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Gif => "image/gif",
        }
    }
}

const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const PNG_IEND: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];

/// `(kind, width, height)` of a PNG or GIF icon, from its header only. The file must start with
/// the right magic, end with its end marker and be at most [`ICON_MAX_BYTES`] and
/// [`ICON_MAX_SIDE`]² pixels.
pub fn icon_info(b: &[u8]) -> Result<(IconKind, u32, u32), String> {
    if b.len() > ICON_MAX_BYTES {
        return Err(format!("icon must be at most {} KB", ICON_MAX_BYTES / 1024));
    }
    let (kind, w, h) = if b.starts_with(&PNG_SIG) {
        // IHDR is always the first chunk: length 13, then width and height (big endian).
        if b.len() < 8 + 25 + 12 || b[8..16] != [0, 0, 0, 13, b'I', b'H', b'D', b'R'] || !b.ends_with(&PNG_IEND) {
            return Err("icon is not a complete PNG".into());
        }
        let be = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        (IconKind::Png, be(16), be(20))
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        // Logical screen width and height (little endian); 0x3B ends the file.
        if b.len() < 14 || b[b.len() - 1] != 0x3B {
            return Err("icon is not a complete GIF".into());
        }
        (IconKind::Gif, u32::from(u16::from_le_bytes([b[6], b[7]])), u32::from(u16::from_le_bytes([b[8], b[9]])))
    } else {
        return Err("icon must be a PNG or GIF file".into());
    };
    if w == 0 || h == 0 || w > ICON_MAX_SIDE || h > ICON_MAX_SIDE {
        return Err(format!("icon must be at most {ICON_MAX_SIDE}x{ICON_MAX_SIDE} pixels"));
    }
    Ok((kind, w, h))
}

/// SHA-256 of `data` as 64 lower-case hex characters (FIPS 180-4).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, c) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*c);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let t1 = hh
                .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let t2 = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22)).wrapping_add((a & b) ^ (a & c) ^ (b & c));
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A valid 1x1 PNG with the given size written into IHDR (CRCs are not checked here).
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = PNG_SIG.to_vec();
        b.extend_from_slice(&[0, 0, 0, 13]);
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b.extend_from_slice(&PNG_IEND);
        b
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let long = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(sha256_hex(long), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        assert_eq!(sha256_hex(&[b'a'; 1000]), "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3");
    }

    #[test]
    fn icon_headers() {
        assert_eq!(icon_info(&png(64, 32)).unwrap(), (IconKind::Png, 64, 32));
        assert_eq!(icon_info(&png(256, 256)).unwrap().0.content_type(), "image/png");
        assert!(icon_info(&png(257, 10)).is_err());
        assert!(icon_info(&png(0, 10)).is_err());
        let mut cut = png(8, 8);
        cut.pop();
        assert!(icon_info(&cut).is_err(), "no IEND");
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[16, 0, 8, 0, 0, 0, 0, 0x3B]);
        assert_eq!(icon_info(&gif).unwrap(), (IconKind::Gif, 16, 8));
        gif[7] = 2; // 512 wide
        assert!(icon_info(&gif).is_err());
        assert!(icon_info(b"<svg onload=alert(1)>").is_err());
        assert!(icon_info(&[0xFF, 0xD8, 0xFF, 0xE0]).is_err(), "JPEG is refused");
        let mut big = png(8, 8);
        big.splice(33..33, std::iter::repeat_n(0u8, ICON_MAX_BYTES));
        assert!(icon_info(&big).unwrap_err().contains("64 KB"));
    }

    #[test]
    fn text_tags_urls_and_mods() {
        assert_eq!(validate_description("  Hello  ").unwrap().as_deref(), Some("Hello"));
        assert_eq!(validate_description("   ").unwrap(), None);
        assert!(validate_description(&"x".repeat(201)).is_err());
        assert!(validate_description("a\u{202E}b").is_err());
        assert!(validate_description("a\nb").is_err());

        assert_eq!(validate_tags(&["PvP", " racing", "pvp"]).unwrap(), ["pvp", "racing"]);
        assert!(validate_tags(&["pvp", "nsfw"]).is_err());
        assert!(validate_tags(&["roleplay", "coop", "pvp", "freeroam", "racing", "drift"]).is_err());

        assert_eq!(validate_https_url("website", "https://Example.org/a?b#c", &[]).unwrap(), "https://example.org/a?b#c");
        for bad in [
            "http://example.org", "https://user@example.org", "https://example.org:8443/", "https://1.2.3.4/",
            "https://localhost/", "https://exa mple.org", "https://example.org/\"x", "javascript:alert(1)",
            "https://-a.org", "https://ex\u{0430}mple.org",
        ] {
            assert!(validate_https_url("website", bad, &[]).is_err(), "{bad}");
        }
        assert!(validate_https_url("mod url", "https://github.com.evil.org/x", &MOD_HOSTS).is_err());
        assert!(validate_https_url("mod url", "https://gist.github.com/x", &MOD_HOSTS).is_err());

        let h = "AB".repeat(32);
        let m = validate_mod(" Menu ", "1.2.0", "https://git.gtahub.st/me/menu/releases", &h).unwrap();
        assert_eq!((m.name.as_str(), m.sha256.as_str()), ("Menu", "ab".repeat(32).as_str()));
        assert!(validate_mod("", "1", "https://github.com/a", &h).is_err());
        assert!(validate_mod("x", "1 2", "https://github.com/a", &h).is_err());
        assert!(validate_mod("x", "1", "https://example.org/a", &h).is_err());
        assert!(validate_mod("x", "1", "https://github.com/a", "abc").is_err());
    }
}

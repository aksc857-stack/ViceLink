// SPDX-License-Identifier: GPL-3.0-or-later
//! Private log reports (`.vlr`): cleaned logs and a short note, sealed with the Vice Link team's
//! public key so only the team (who hold the private key) can open them. Players and server
//! owners can then post the file anywhere (a bug report, Discord) without exposing anything.
//!
//! File layout (all integers little-endian):
//!
//! ```text
//! "VLR1" | version u8 (= 1) | sender's one-time X25519 public key (32) | ChaCha20-Poly1305 ciphertext + tag
//! ```
//!
//! - Key: X25519(one-time secret, team public key), then HKDF-SHA256 (salt `vicelink-report-v1`,
//!   info = `"VLR1" | one-time public | team public`) gives the 32-byte key and the 12-byte nonce.
//!   Each report has a fresh one-time key, so each key/nonce pair is used once.
//! - The 37 header bytes are the AEAD's associated data: changing any byte of the file fails.
//! - Plaintext: deflate of `u32 meta_len | meta JSON | u32 file count | { u16 name_len | name |
//!   u32 len | UTF-8 text }*`, at most [`MAX_BUNDLE_BYTES`] before compression.
//!
//! Everything put into a [`Bundle`] goes through [`privacy::scrub_text`] first.

pub mod privacy;

use std::fmt;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

pub use privacy::mask_ips;

/// First four bytes of every report.
pub const MAGIC: [u8; 4] = *b"VLR1";
/// Format version after the magic.
pub const FORMAT_VERSION: u8 = 1;
/// File extension (without the dot).
pub const EXTENSION: &str = "vlr";
/// Largest bundle before compression: metadata, names and texts together.
pub const MAX_BUNDLE_BYTES: usize = 20 * 1024 * 1024;
/// Longest note a player or owner can attach.
pub const MAX_NOTE_CHARS: usize = 500;
/// Most files in one bundle.
pub const MAX_FILES: usize = 64;
const HEADER_LEN: usize = 4 + 1 + 32;
const TAG_LEN: usize = 16;
const HKDF_SALT: &[u8] = b"vicelink-report-v1";

/// All zeros: not a usable X25519 key, so reports are refused until the real key is set.
pub const PLACEHOLDER_PUBLIC_KEY: [u8; 32] = [0; 32];

/// The Vice Link team's report public key, compiled into the mod and the server.
// Made with `vlr keygen` (docs/REPORTS.md "Team key"); the private key is kept offline, never in
// the repository.
pub const TEAM_PUBLIC_KEY: [u8; 32] = [0xb3, 0xdb, 0x1b, 0x32, 0xcf, 0xa7, 0xbb, 0x7a, 0x69, 0x78, 0x42, 0x47, 0x08, 0x4f, 0x93, 0x7b, 0x13, 0xcf, 0xf4, 0x2d, 0x8a, 0x3f, 0x3f, 0x08, 0xb0, 0x8d, 0xb3, 0x56, 0x21, 0x26, 0x30, 0x03];

/// `true` once [`TEAM_PUBLIC_KEY`] is a real key.
pub fn team_key_is_set() -> bool {
    TEAM_PUBLIC_KEY != PLACEHOLDER_PUBLIC_KEY
}

/// Why a report could not be made or opened.
#[derive(Debug, PartialEq, Eq)]
pub enum ReportError {
    /// The bundle is bigger than [`MAX_BUNDLE_BYTES`] before compression.
    TooBig { bytes: usize, max: usize },
    /// This build still has [`PLACEHOLDER_PUBLIC_KEY`].
    NoTeamKey,
    /// The public key is not usable (all zeros or a low-order point).
    BadKey,
    /// The operating system gave no random bytes.
    Random,
    /// Not a `.vlr` file, or a version this build doesn't know.
    NotAReport,
    /// Wrong private key, or the file was changed or cut.
    Decrypt,
    /// Opened, but the inside is malformed.
    Corrupt(&'static str),
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooBig { bytes, max } => write!(
                f,
                "the report would be {} MB, more than the {} MB limit",
                bytes.div_ceil(1024 * 1024),
                max / (1024 * 1024)
            ),
            Self::NoTeamKey => write!(f, "this build has no Vice Link team key yet, so reports are turned off"),
            Self::BadKey => write!(f, "the public key is not a usable X25519 key"),
            Self::Random => write!(f, "the system gave no random numbers"),
            Self::NotAReport => write!(f, "not a Vice Link report (.vlr) or a newer format"),
            Self::Decrypt => write!(f, "cannot open: wrong private key, or the file was changed"),
            Self::Corrupt(what) => write!(f, "the report is damaged ({what})"),
        }
    }
}

impl std::error::Error for ReportError {}

/// What the report is about.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    /// `client` or `server`.
    pub kind: String,
    /// Vice Link version, e.g. `0.20.0`.
    pub version: String,
    /// `release`/`debug`, OS and CPU, e.g. `release windows x86_64`.
    pub build: String,
    /// Game build the mod was made for (client), empty for the server.
    #[serde(default)]
    pub game_build: String,
    /// Seconds since 1970 (UTC) when the report was made.
    pub created_unix: u64,
    /// The sender's short note (cleaned like the logs).
    #[serde(default)]
    pub note: String,
}

/// Cleaned text files plus [`Meta`]; sealed with [`seal`], read back with [`open`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    meta: Meta,
    files: Vec<(String, String)>,
}

impl Bundle {
    /// A bundle with `meta`; the note is cleaned and cut to [`MAX_NOTE_CHARS`].
    pub fn new(mut meta: Meta) -> Self {
        let note: String = meta.note.chars().filter(|c| !c.is_control()).collect();
        meta.note = privacy::scrub_text(note.trim()).chars().take(MAX_NOTE_CHARS).collect();
        Self { meta, files: Vec::new() }
    }

    /// Adds a text file after [`privacy::scrub_text`]. Names keep only `A-Z a-z 0-9 . _ -`.
    pub fn add(&mut self, name: &str, text: &str) {
        self.files.push((clean_name(name), privacy::scrub_text(text)));
    }

    pub fn meta(&self) -> &Meta {
        &self.meta
    }

    /// `(name, text)` of every file, in the order added.
    pub fn files(&self) -> &[(String, String)] {
        &self.files
    }

    fn encode(&self) -> Result<Vec<u8>, ReportError> {
        let meta = serde_json::to_vec(&self.meta).map_err(|_| ReportError::Corrupt("metadata"))?;
        let size = 8 + meta.len() + self.files.iter().map(|(n, t)| 6 + n.len() + t.len()).sum::<usize>();
        if size > MAX_BUNDLE_BYTES {
            return Err(ReportError::TooBig { bytes: size, max: MAX_BUNDLE_BYTES });
        }
        if self.files.len() > MAX_FILES {
            return Err(ReportError::Corrupt("too many files"));
        }
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
        out.extend_from_slice(&meta);
        out.extend_from_slice(&(self.files.len() as u32).to_le_bytes());
        for (name, text) in &self.files {
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&(text.len() as u32).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        Ok(out)
    }

    fn decode(b: &[u8]) -> Result<Self, ReportError> {
        let mut r = Reader(b);
        let meta_len = r.u32()? as usize;
        let meta: Meta = serde_json::from_slice(r.take(meta_len)?).map_err(|_| ReportError::Corrupt("metadata"))?;
        let count = r.u32()? as usize;
        if count > MAX_FILES {
            return Err(ReportError::Corrupt("too many files"));
        }
        let mut files = Vec::with_capacity(count);
        for _ in 0..count {
            let n = r.u16()? as usize;
            let name = std::str::from_utf8(r.take(n)?).map_err(|_| ReportError::Corrupt("file name"))?;
            if name.is_empty() || clean_name(name) != name {
                return Err(ReportError::Corrupt("file name"));
            }
            let len = r.u32()? as usize;
            let text = std::str::from_utf8(r.take(len)?).map_err(|_| ReportError::Corrupt("file text"))?;
            files.push((name.to_owned(), text.to_owned()));
        }
        if !r.0.is_empty() {
            return Err(ReportError::Corrupt("trailing bytes"));
        }
        Ok(Self { meta, files })
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ReportError> {
        if n > self.0.len() {
            return Err(ReportError::Corrupt("cut short"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn u16(&mut self) -> Result<u16, ReportError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap_or_default()))
    }
    fn u32(&mut self) -> Result<u32, ReportError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap_or_default()))
    }
}

/// A file name safe to write on any system: `A-Z a-z 0-9 . _ -`, no leading dot, at most 100.
fn clean_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .take(100)
        .collect();
    let s = s.trim_start_matches('.').to_owned();
    if s.is_empty() { "file".into() } else { s }
}

fn derive(shared: &[u8; 32], sender: &[u8; 32], recipient: &[u8; 32]) -> ([u8; 32], [u8; 12]) {
    let hk = Hkdf::<Sha256>::new(Some(HKDF_SALT), shared);
    let mut info = [0u8; 4 + 32 + 32];
    info[..4].copy_from_slice(&MAGIC);
    info[4..36].copy_from_slice(sender);
    info[36..].copy_from_slice(recipient);
    let mut okm = [0u8; 44];
    // 44 bytes is far below HKDF-SHA256's 8160-byte limit, so this cannot fail.
    hk.expand(&info, &mut okm).expect("HKDF output length");
    let mut key = [0u8; 32];
    let mut nonce = [0u8; 12];
    key.copy_from_slice(&okm[..32]);
    nonce.copy_from_slice(&okm[32..]);
    (key, nonce)
}

/// Seals `bundle` for the holder of `recipient`'s private key.
pub fn seal(bundle: &Bundle, recipient: &[u8; 32]) -> Result<Vec<u8>, ReportError> {
    let plain = bundle.encode()?;
    let packed = miniz_oxide::deflate::compress_to_vec(&plain, 6);
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|_| ReportError::Random)?;
    let one_time = StaticSecret::from(seed);
    let sender = PublicKey::from(&one_time);
    let shared = one_time.diffie_hellman(&PublicKey::from(*recipient));
    if !shared.was_contributory() {
        return Err(ReportError::BadKey);
    }
    let (key, nonce) = derive(shared.as_bytes(), sender.as_bytes(), recipient);
    let mut out = Vec::with_capacity(HEADER_LEN + packed.len() + TAG_LEN);
    out.extend_from_slice(&MAGIC);
    out.push(FORMAT_VERSION);
    out.extend_from_slice(sender.as_bytes());
    let sealed = ChaCha20Poly1305::new(Key::from_slice(&key))
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: &packed, aad: &out[..HEADER_LEN] })
        .map_err(|_| ReportError::Corrupt("encrypt"))?;
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// Seals `bundle` with [`TEAM_PUBLIC_KEY`]; refused while it is the placeholder.
pub fn seal_for_team(bundle: &Bundle) -> Result<Vec<u8>, ReportError> {
    if !team_key_is_set() {
        return Err(ReportError::NoTeamKey);
    }
    seal(bundle, &TEAM_PUBLIC_KEY)
}

/// Opens a report with the team's private key.
pub fn open(file: &[u8], private_key: &[u8; 32]) -> Result<Bundle, ReportError> {
    if file.len() < HEADER_LEN + TAG_LEN || file[..4] != MAGIC || file[4] != FORMAT_VERSION {
        return Err(ReportError::NotAReport);
    }
    let mut sender = [0u8; 32];
    sender.copy_from_slice(&file[5..HEADER_LEN]);
    let secret = StaticSecret::from(*private_key);
    let recipient = PublicKey::from(&secret);
    let shared = secret.diffie_hellman(&PublicKey::from(sender));
    if !shared.was_contributory() {
        return Err(ReportError::Decrypt);
    }
    let (key, nonce) = derive(shared.as_bytes(), &sender, recipient.as_bytes());
    let packed = ChaCha20Poly1305::new(Key::from_slice(&key))
        .decrypt(Nonce::from_slice(&nonce), Payload { msg: &file[HEADER_LEN..], aad: &file[..HEADER_LEN] })
        .map_err(|_| ReportError::Decrypt)?;
    let plain = miniz_oxide::inflate::decompress_to_vec_with_limit(&packed, MAX_BUNDLE_BYTES)
        .map_err(|_| ReportError::Corrupt("compressed data or over the size limit"))?;
    Bundle::decode(&plain)
}

/// A new `(private, public)` key pair from OS randomness.
pub fn generate_keypair() -> Result<([u8; 32], [u8; 32]), ReportError> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|_| ReportError::Random)?;
    let secret = StaticSecret::from(seed);
    let public = PublicKey::from(&secret).to_bytes();
    Ok((secret.to_bytes(), public))
}

/// The public key belonging to `private_key`.
pub fn public_key_of(private_key: &[u8; 32]) -> [u8; 32] {
    PublicKey::from(&StaticSecret::from(*private_key)).to_bytes()
}

/// Lowercase hex of `bytes`.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A 32-byte key from 64 hex digits (spaces and line breaks around it are ignored).
pub fn key_from_hex(text: &str) -> Option<[u8; 32]> {
    let t = text.trim();
    if t.len() != 64 || !t.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// `<prefix>-YYYY-MM-DD_HHMMSS.vlr` from UTC date parts.
pub fn file_name(prefix: &str, (y, mo, d, h, mi, s): (i64, u32, u32, u32, u32, u32)) -> String {
    format!("{prefix}-{y:04}-{mo:02}-{d:02}_{h:02}{mi:02}{s:02}.{EXTENSION}")
}

/// Writes `bytes` to `dir/name`, creating `dir`; never overwrites an existing file.
pub fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(path)
}

#[cfg(test)]
mod tests;

// SPDX-License-Identifier: GPL-3.0-or-later
//! A script's own small key/value store, `scripts/<name>.kv`: one `hex(key) TAB hex(value)` line
//! per entry, written crash-safe ([`crate::fsutil::write_atomic`]) when it changed.

use std::collections::BTreeMap;
use std::path::PathBuf;

pub const MAX_KEY: usize = 64;
pub const MAX_VALUE: usize = 4096;
/// All keys and values of one script together.
pub const MAX_TOTAL: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum KvError {
    /// Empty key, or key / value over [`MAX_KEY`] / [`MAX_VALUE`].
    Size,
    /// The store would pass [`MAX_TOTAL`].
    Full,
}

#[derive(Debug, Default)]
pub struct Kv {
    map: BTreeMap<Vec<u8>, Vec<u8>>,
    used: usize,
    file: Option<PathBuf>,
    dirty: bool,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

impl Kv {
    /// Reads `file`; lines that do not parse or do not fit the caps are skipped.
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut kv = Self { file, ..Self::default() };
        if let Some(text) = kv.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
            for line in text.lines().filter(|l| !l.starts_with(';')) {
                let Some((k, v)) = line.split_once('\t') else { continue };
                if let (Some(k), Some(v)) = (unhex(k), unhex(v)) {
                    let _ = kv.set(&k, &v);
                }
            }
        }
        kv.dirty = false;
        kv
    }

    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.map.get(key).map(Vec::as_slice)
    }

    pub fn set(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        if key.is_empty() || key.len() > MAX_KEY || value.len() > MAX_VALUE {
            return Err(KvError::Size);
        }
        let old = self.map.get(key).map_or(0, |v| key.len() + v.len());
        let used = self.used - old + key.len() + value.len();
        if used > MAX_TOTAL {
            return Err(KvError::Full);
        }
        self.used = used;
        self.map.insert(key.to_vec(), value.to_vec());
        self.dirty = true;
        Ok(())
    }

    pub fn delete(&mut self, key: &[u8]) -> bool {
        let Some(v) = self.map.remove(key) else { return false };
        self.used -= key.len() + v.len();
        self.dirty = true;
        true
    }

    /// Writes the file if something changed; the error says why it could not.
    pub fn flush(&mut self) -> Result<(), String> {
        let Some(f) = self.file.as_ref().filter(|_| self.dirty) else { return Ok(()) };
        let mut text = String::from("; Vice Link script store: hex key, tab, hex value\n");
        for (k, v) in &self.map {
            text.push_str(&format!("{}\t{}\n", hex(k), hex(v)));
        }
        crate::fsutil::write_atomic(f, text.as_bytes()).map_err(|e| format!("could not save {}: {e}", f.display()))?;
        self.dirty = false;
        Ok(())
    }
}

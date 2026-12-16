// SPDX-License-Identifier: GPL-3.0-or-later
//! Reader for `data/ttdb/ui/ttdb_ui.ttpf` (RDS5 chunked pool + ETPF catalog), the game's
//! texture pool for item pictures (port of SparkIV's `TtpfPool`, GPL-3). Only zlib and raw
//! chunks are read: the weapon pictures we use are stored that way.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

struct Chunk {
    src: u64,
    packed: usize,
    virt: u64,
    size: u64,
    codec: u8,
}

struct Tex {
    w: usize,
    h: usize,
    mips: usize,
    fmt: u32,
    dim: u32,
    mode: u32,
    voff: u64,
}

pub struct Pool {
    f: File,
    chunks: Vec<Chunk>,
    by_key: HashMap<u64, Tex>,
    /// Asset keys in catalog order (tests map SparkIV export names to keys).
    #[cfg_attr(not(test), allow(dead_code))]
    order: Vec<u64>,
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn read_at(f: &mut File, at: u64, n: usize) -> Result<Vec<u8>, String> {
    let mut v = vec![0u8; n];
    f.seek(SeekFrom::Start(at)).and_then(|_| f.read_exact(&mut v)).map_err(|e| format!("read {n} bytes at {at:#x}: {e}"))?;
    Ok(v)
}

impl Pool {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let h = read_at(&mut f, 0, 24)?;
        if &h[..4] != b"RDS5" {
            return Err("not an RDS5 pool".into());
        }
        let n = u32_at(&h, 4) as usize;
        if !(2..=1_000_000).contains(&n) {
            return Err(format!("bad chunk count {n}"));
        }
        let idx = read_at(&mut f, 24, (n - 1) * 8)?;
        let src = |v: u64| (v & 0x3FF_FFFF) * 256;
        let virt = |v: u64| ((v >> 30) & 0x3F_FFFF) * 4096;
        let mut chunks = Vec::with_capacity(n - 2);
        for i in 0..n - 2 {
            let (a, b) = (u64_at(&idx, i * 8), u64_at(&idx, i * 8 + 8));
            let packed = src(b).checked_sub(src(a) + (a >> 52)).ok_or("bad chunk index")? as usize;
            chunks.push(Chunk { src: src(a), packed, virt: virt(a), size: virt(b).saturating_sub(virt(a)), codec: ((a >> 26) & 0xF) as u8 });
        }
        let etpf = (24 + (n as u64 - 1) * 8).div_ceil(256) * 256;
        let e = read_at(&mut f, etpf, 16)?;
        if &e[..4] != b"ETPF" {
            return Err("no ETPF catalog".into());
        }
        let (count, t1len) = (u32_at(&e, 8) as usize, u32_at(&e, 12) as usize);
        if count > 1_000_000 || t1len < count * 24 || t1len > 64 << 20 {
            return Err("bad ETPF sizes".into());
        }
        let t1 = read_at(&mut f, etpf + 16, t1len)?;
        let mut by_key = HashMap::with_capacity(count);
        let mut order = Vec::with_capacity(count);
        for i in 0..count {
            let (w0, w1, w2) = (u32_at(&t1, i * 16), u32_at(&t1, i * 16 + 4), u32_at(&t1, i * 16 + 8));
            let tex = Tex {
                w: (w0 & 0x3FFF) as usize + 1,
                h: ((w0 >> 14) & 0x3FFF) as usize + 1,
                mips: (w0 >> 28) as usize + (w1 & 7) as usize,
                fmt: (w1 >> 3) & 0x7F,
                dim: (w1 >> 21) & 3,
                mode: w1 >> 23,
                voff: u64::from(w2 & 0x1F_FFFF) * 4096,
            };
            let key = u64_at(&t1, count * 16 + i * 8);
            order.push(key);
            by_key.insert(key, tex);
        }
        Ok(Self { f, chunks, by_key, order })
    }

    /// Asset key of catalog entry `i` (SparkIV's `texture_<i>` export order).
    #[cfg(test)]
    pub fn key_at(&self, i: usize) -> Option<u64> {
        self.order.get(i).copied()
    }

    /// `(dxgi format, width, height, linear mip-0 blocks)` of the picture with asset `key`.
    pub fn mip0(&mut self, key: u64) -> Result<(u32, usize, usize, Vec<u8>), String> {
        let t = self.by_key.get(&key).ok_or_else(|| format!("asset {key:016x} not in pool"))?;
        if t.dim != 1 {
            return Err(format!("asset {key:016x}: not a 2D texture"));
        }
        let (fmt, w, h) = (t.fmt, t.w, t.h);
        let m = crate::tiling::mip0(t.w, t.h, t.fmt, t.mips, if t.mode & 6 == 0 { 65536 } else { 4096 })
            .ok_or_else(|| format!("asset {key:016x}: format {fmt} not supported"))?;
        let start = t.voff + m.off as u64;
        let end = start + m.region as u64;
        let mut buf = vec![0u8; m.region];
        let first = self.chunks.partition_point(|c| c.virt + c.size <= start);
        for c in &self.chunks[first..] {
            if c.virt >= end {
                break;
            }
            let raw = read_at(&mut self.f, c.src, c.packed)?;
            let data = match c.codec {
                0 => raw,
                8 => {
                    let mut out = Vec::with_capacity(c.size as usize);
                    crate::inflate::inflate_zlib(&raw, &mut out, c.size as usize).map_err(|e| format!("chunk at {:#x}: {}", c.src, e.0))?;
                    out
                }
                k => return Err(format!("asset {key:016x}: chunk codec {k} not supported")),
            };
            let (a, b) = (start.max(c.virt), end.min(c.virt + c.size));
            let src = data.get((a - c.virt) as usize..(b - c.virt) as usize).ok_or("short chunk")?;
            buf[(a - start) as usize..(b - start) as usize].copy_from_slice(src);
        }
        Ok((fmt, w, h, m.detile(&buf).ok_or("tile outside region")?))
    }
}

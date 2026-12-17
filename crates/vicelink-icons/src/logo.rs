// SPDX-License-Identifier: GPL-3.0-or-later
//! Server logos (0.24.0): a server's PNG or GIF icon (at most 64 KB and 256 x 256, checked by
//! `listing::icon_info` before it gets here) decoded to [`LOGO_PX`]-square RGBA frames. The
//! bytes come from the internet, so every size is checked and every loop is bounded.

use crate::inflate::inflate_zlib;

/// Side of one decoded frame.
pub const LOGO_PX: usize = 64;
/// Most frames kept from a GIF; longer ones keep every n-th frame, with the time between them.
pub const MAX_FRAMES: usize = 36;
const MAX_SIDE: usize = 256;
/// Largest side of a player's picture (the list service checks the same).
const PICTURE_MAX_SIDE: usize = 1024;
/// Frames read from a GIF before giving up on the rest (each is at most 256 x 256).
const MAX_GIF_FRAMES: usize = 256;

/// One frame: [`LOGO_PX`]² RGBA8 (straight alpha), shown for `delay_ms` (0 for a still logo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

/// Decodes a PNG or GIF logo to at most [`MAX_FRAMES`] frames, scaled to fit [`LOGO_PX`]².
pub fn decode(bytes: &[u8]) -> Result<Vec<Frame>, String> {
    let frames = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (w, h, px) = png(bytes)?;
        vec![(w, h, px, 0)]
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        gif(bytes)?
    } else {
        return Err("not a PNG or GIF".into());
    };
    Ok(thin(frames).into_iter().map(|(w, h, px, delay_ms)| Frame { rgba: fit(&px, w, h, LOGO_PX), delay_ms }).collect())
}

/// A player's picture (0.25.0): a PNG of at most 1024 px a side, scaled to fit a `px`² RGBA square.
pub fn decode_picture(bytes: &[u8], px: usize) -> Result<Vec<u8>, String> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("not a PNG".into());
    }
    let (w, h, rgba) = png_max(bytes, PICTURE_MAX_SIDE)?;
    Ok(fit(&rgba, w, h, px.max(1)))
}

type Raw = (usize, usize, Vec<u8>, u32);

/// At most [`MAX_FRAMES`]: every n-th frame, each lasting as long as the frames it stands for.
fn thin(frames: Vec<Raw>) -> Vec<Raw> {
    let step = frames.len().div_ceil(MAX_FRAMES).max(1);
    let mut out: Vec<Raw> = Vec::new();
    for (i, f) in frames.into_iter().enumerate() {
        if i % step == 0 {
            out.push(f);
        } else if let Some(last) = out.last_mut() {
            last.3 = last.3.saturating_add(f.3);
        }
    }
    out
}

/// Contain-fit into a transparent `side`² square, area-averaged with premultiplied alpha.
fn fit(px: &[u8], w: usize, h: usize, side: usize) -> Vec<u8> {
    let s = (side as f32 / w as f32).min(side as f32 / h as f32);
    let (nw, nh) = (((w as f32 * s).round() as usize).clamp(1, side), ((h as f32 * s).round() as usize).clamp(1, side));
    let src: Vec<f32> = px
        .chunks(4)
        .flat_map(|p| {
            let a = f32::from(p[3]) / 255.0;
            [f32::from(p[0]) * a, f32::from(p[1]) * a, f32::from(p[2]) * a, f32::from(p[3])]
        })
        .collect();
    let r = crate::resize_axis(&crate::resize_axis(&src, w, h, nw, h, true), nw, h, nw, nh, false);
    let (ox, oy) = ((side - nw) / 2, (side - nh) / 2);
    let mut out = vec![0u8; side * side * 4];
    for y in 0..nh {
        for x in 0..nw {
            let p = &r[(y * nw + x) * 4..][..4];
            let a = p[3].clamp(0.0, 255.0);
            let un = |c: f32| if a > 0.0 { (c / (a / 255.0)).round().clamp(0.0, 255.0) as u8 } else { 0 };
            let q = ((oy + y) * side + ox + x) * 4;
            out[q..q + 4].copy_from_slice(&[un(p[0]), un(p[1]), un(p[2]), a.round() as u8]);
        }
    }
    out
}

fn side(w: usize, h: usize, max: usize) -> Result<(), String> {
    if w == 0 || h == 0 || w > max || h > max {
        return Err(format!("picture is {w}x{h}; 1 to {max} pixels a side"));
    }
    Ok(())
}

// ---- PNG ----

fn png(b: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    png_max(b, MAX_SIDE)
}

fn png_max(b: &[u8], max_side: usize) -> Result<(usize, usize, Vec<u8>), String> {
    let be = |o: usize| b.get(o..o + 4).map(|v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]) as usize);
    let (mut pos, mut hdr, mut plte, mut trns, mut idat) = (8usize, None, Vec::new(), Vec::new(), Vec::new());
    while let (Some(len), Some(kind)) = (be(pos), b.get(pos + 4..pos + 8)) {
        let data = b.get(pos + 8..pos + 8 + len).ok_or("PNG chunk runs past the end")?;
        match kind {
            b"IHDR" if data.len() == 13 => hdr = Some((be(pos + 8).unwrap_or(0), be(pos + 12).unwrap_or(0), data[8], data[9], data[12])),
            b"PLTE" => plte = data.to_vec(),
            b"tRNS" => trns = data.to_vec(),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    let (w, h, depth, color, interlace) = hdr.ok_or("PNG has no header")?;
    side(w, h, max_side)?;
    let channels = match (color, depth) {
        (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) => 1,
        (2, 8 | 16) => 3,
        (4, 8 | 16) => 2,
        (6, 8 | 16) => 4,
        _ => return Err(format!("PNG colour type {color} at {depth} bits is not valid")),
    };
    if color == 3 && plte.is_empty() {
        return Err("PNG palette missing".into());
    }
    let bits = channels * usize::from(depth);
    let bpp = bits.div_ceil(8);
    // Adam7 passes: (x0, y0, dx, dy); a plain image is one pass of every pixel.
    let passes: &[(usize, usize, usize, usize)] = match interlace {
        0 => &[(0, 0, 1, 1)],
        1 => &[(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)],
        _ => return Err("PNG interlace method not valid".into()),
    };
    let limit = passes.iter().map(|&(x0, y0, dx, dy)| (w.saturating_sub(x0).div_ceil(dx) * bits).div_ceil(8).saturating_add(1) * h.saturating_sub(y0).div_ceil(dy)).sum::<usize>();
    let mut raw = Vec::new();
    inflate_zlib(&idat, &mut raw, limit).map_err(|e| format!("PNG data: {}", e.0))?;
    let mut out = vec![0u8; w * h * 4];
    let mut at = 0usize;
    for &(x0, y0, dx, dy) in passes {
        let (pw, ph) = (w.saturating_sub(x0).div_ceil(dx), h.saturating_sub(y0).div_ceil(dy));
        if pw == 0 || ph == 0 {
            continue;
        }
        let stride = (pw * bits).div_ceil(8);
        let mut prev = vec![0u8; stride];
        for py in 0..ph {
            let line = raw.get(at..at + 1 + stride).ok_or("PNG data too short")?;
            at += 1 + stride;
            let mut cur = line[1..].to_vec();
            unfilter(line[0], &mut cur, &prev, bpp)?;
            for px in 0..pw {
                let rgba = png_pixel(&cur, px, color, depth, &plte, &trns);
                let q = ((y0 + py * dy) * w + x0 + px * dx) * 4;
                out[q..q + 4].copy_from_slice(&rgba);
            }
            prev = cur;
        }
    }
    Ok((w, h, out))
}

fn unfilter(kind: u8, cur: &mut [u8], prev: &[u8], bpp: usize) -> Result<(), String> {
    for i in 0..cur.len() {
        let a = if i >= bpp { cur[i - bpp] } else { 0 };
        let (b, c) = (prev[i], if i >= bpp { prev[i - bpp] } else { 0 });
        let add = match kind {
            0 => 0,
            1 => a,
            2 => b,
            3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
            4 => {
                let p = i16::from(a) + i16::from(b) - i16::from(c);
                let (pa, pb, pc) = ((p - i16::from(a)).abs(), (p - i16::from(b)).abs(), (p - i16::from(c)).abs());
                if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
            }
            _ => return Err(format!("PNG filter {kind} not valid")),
        };
        cur[i] = cur[i].wrapping_add(add);
    }
    Ok(())
}

fn png_pixel(line: &[u8], x: usize, color: u8, depth: u8, plte: &[u8], trns: &[u8]) -> [u8; 4] {
    let sample = |i: usize| -> u16 {
        match depth {
            16 => u16::from_be_bytes([line[i * 2], line[i * 2 + 1]]),
            8 => u16::from(line[i]),
            d => {
                let bit = i * usize::from(d);
                u16::from((line[bit / 8] >> (8 - usize::from(d) - bit % 8)) & ((1u8 << d) - 1))
            }
        }
    };
    let to8 = |v: u16| -> u8 {
        match depth {
            16 => (v >> 8) as u8,
            8 => v as u8,
            d => (u32::from(v) * 255 / ((1u32 << d) - 1)) as u8,
        }
    };
    let trns16 = |i: usize| trns.get(i * 2..i * 2 + 2).map(|v| u16::from_be_bytes([v[0], v[1]]));
    match color {
        0 => {
            let v = sample(x);
            [to8(v), to8(v), to8(v), if trns16(0) == Some(v) { 0 } else { 255 }]
        }
        2 => {
            let (r, g, b) = (sample(x * 3), sample(x * 3 + 1), sample(x * 3 + 2));
            let clear = trns.len() >= 6 && (trns16(0), trns16(1), trns16(2)) == (Some(r), Some(g), Some(b));
            [to8(r), to8(g), to8(b), if clear { 0 } else { 255 }]
        }
        3 => {
            let i = usize::from(sample(x));
            match plte.get(i * 3..i * 3 + 3) {
                Some(c) => [c[0], c[1], c[2], trns.get(i).copied().unwrap_or(255)],
                None => [0, 0, 0, 0],
            }
        }
        4 => {
            let v = to8(sample(x * 2));
            [v, v, v, to8(sample(x * 2 + 1))]
        }
        _ => [to8(sample(x * 4)), to8(sample(x * 4 + 1)), to8(sample(x * 4 + 2)), to8(sample(x * 4 + 3))],
    }
}

// ---- GIF ----

fn gif(b: &[u8]) -> Result<Vec<Raw>, String> {
    let le = |o: usize| b.get(o..o + 2).map(|v| usize::from(u16::from_le_bytes([v[0], v[1]]))).ok_or("GIF ended early");
    let (w, h) = (le(6)?, le(8)?);
    side(w, h, MAX_SIDE)?;
    let flags = *b.get(10).ok_or("GIF ended early")?;
    let mut pos = 13;
    let mut global = Vec::new();
    if flags & 0x80 != 0 {
        let n = 3 << ((flags & 7) + 1);
        global = b.get(pos..pos + n).ok_or("GIF colour table cut")?.to_vec();
        pos += n;
    }
    let mut canvas = vec![0u8; w * h * 4];
    let mut frames: Vec<Raw> = Vec::new();
    let (mut delay, mut clear_index, mut disposal) = (0u32, None::<u8>, 0u8);
    loop {
        match b.get(pos).copied() {
            Some(0x21) => {
                let label = *b.get(pos + 1).ok_or("GIF ended early")?;
                pos += 2;
                if label == 0xF9 && b.get(pos) == Some(&4) {
                    let f = *b.get(pos + 1).ok_or("GIF ended early")?;
                    disposal = (f >> 2) & 7;
                    delay = u32::try_from(le(pos + 2)?).unwrap_or(0) * 10;
                    clear_index = (f & 1 != 0).then(|| b.get(pos + 4).copied()).flatten();
                }
                pos = skip_blocks(b, pos)?;
            }
            Some(0x2C) => {
                let (fx, fy, fw, fh) = (le(pos + 1)?, le(pos + 3)?, le(pos + 5)?, le(pos + 7)?);
                let f = *b.get(pos + 9).ok_or("GIF ended early")?;
                pos += 10;
                let local;
                let table = if f & 0x80 != 0 {
                    let n = 3 << ((f & 7) + 1);
                    local = b.get(pos..pos + n).ok_or("GIF colour table cut")?.to_vec();
                    pos += n;
                    &local
                } else {
                    &global
                };
                let min_code = *b.get(pos).ok_or("GIF ended early")?;
                let mut data = Vec::new();
                let end = gather_blocks(b, pos + 1, &mut data)?;
                pos = end;
                let idx = lzw(&data, min_code, fw * fh)?;
                let before = (disposal == 3).then(|| canvas.clone());
                let rows: Vec<usize> = if f & 0x40 != 0 {
                    [(0, 8), (4, 8), (2, 4), (1, 2)].iter().flat_map(|&(s, d)| (s..fh).step_by(d)).collect()
                } else {
                    (0..fh).collect()
                };
                for (i, &c) in idx.iter().enumerate() {
                    let (x, y) = (fx + i % fw.max(1), fy + rows.get(i / fw.max(1)).copied().unwrap_or(usize::MAX));
                    if x >= w || y >= h || Some(c) == clear_index {
                        continue;
                    }
                    if let Some(rgb) = table.get(usize::from(c) * 3..usize::from(c) * 3 + 3) {
                        canvas[(y * w + x) * 4..][..4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                    }
                }
                frames.push((w, h, canvas.clone(), delay.max(if delay == 0 { 0 } else { 20 })));
                if frames.len() >= MAX_GIF_FRAMES {
                    break;
                }
                match disposal {
                    2 => {
                        for y in fy..(fy + fh).min(h) {
                            for x in fx..(fx + fw).min(w) {
                                canvas[(y * w + x) * 4..][..4].fill(0);
                            }
                        }
                    }
                    3 => canvas = before.unwrap_or(canvas),
                    _ => {}
                }
                (delay, clear_index, disposal) = (0, None, 0);
            }
            Some(0x3B) | None => break,
            Some(x) => return Err(format!("GIF block {x:#04x} not valid")),
        }
    }
    if frames.is_empty() {
        return Err("GIF has no picture".into());
    }
    // A still GIF is shown as a still logo; a moving one with no delays gets 100 ms a frame.
    if frames.len() > 1 {
        for f in &mut frames {
            if f.3 == 0 {
                f.3 = 100;
            }
        }
    } else {
        frames[0].3 = 0;
    }
    Ok(frames)
}

fn skip_blocks(b: &[u8], mut pos: usize) -> Result<usize, String> {
    loop {
        let n = usize::from(*b.get(pos).ok_or("GIF ended early")?);
        pos += 1 + n;
        if n == 0 {
            return Ok(pos);
        }
    }
}

fn gather_blocks(b: &[u8], mut pos: usize, out: &mut Vec<u8>) -> Result<usize, String> {
    loop {
        let n = usize::from(*b.get(pos).ok_or("GIF ended early")?);
        if n == 0 {
            return Ok(pos + 1);
        }
        out.extend_from_slice(b.get(pos + 1..pos + 1 + n).ok_or("GIF data cut")?);
        pos += 1 + n;
    }
}

/// GIF LZW, stopping at `want` indices (extra data is ignored, missing data reads as 0).
fn lzw(data: &[u8], min_code: u8, want: usize) -> Result<Vec<u8>, String> {
    if !(2..=8).contains(&min_code) {
        return Err(format!("GIF code size {min_code} not valid"));
    }
    let (clear, eoi) = (1u16 << min_code, (1u16 << min_code) + 1);
    // Each entry: (prefix code, last byte, length).
    let mut dict: Vec<(u16, u8, u16)> = Vec::with_capacity(4096);
    let reset = |d: &mut Vec<(u16, u8, u16)>| {
        d.clear();
        d.extend((0..clear).map(|i| (u16::MAX, i as u8, 1)));
        d.push((u16::MAX, 0, 0));
        d.push((u16::MAX, 0, 0));
    };
    reset(&mut dict);
    let (mut size, mut bit, mut prev) = (u32::from(min_code) + 1, 0usize, None::<u16>);
    let mut out = Vec::with_capacity(want);
    let mut buf = Vec::new();
    while out.len() < want && bit + size as usize <= data.len() * 8 {
        let mut code = 0u16;
        for k in 0..size as usize {
            code |= u16::from((data[(bit + k) / 8] >> ((bit + k) % 8)) & 1) << k;
        }
        bit += size as usize;
        if code == clear {
            reset(&mut dict);
            size = u32::from(min_code) + 1;
            prev = None;
            continue;
        }
        if code == eoi {
            break;
        }
        let first_of = |d: &Vec<(u16, u8, u16)>, mut c: u16| {
            while d[usize::from(c)].0 != u16::MAX {
                c = d[usize::from(c)].0;
            }
            d[usize::from(c)].1
        };
        let emit = |d: &Vec<(u16, u8, u16)>, c: u16, buf: &mut Vec<u8>| {
            buf.clear();
            let mut c = c;
            loop {
                buf.push(d[usize::from(c)].1);
                if d[usize::from(c)].0 == u16::MAX {
                    break;
                }
                c = d[usize::from(c)].0;
            }
            buf.reverse();
        };
        match prev {
            None => {
                if usize::from(code) >= dict.len() {
                    return Err("GIF data not valid".into());
                }
                emit(&dict, code, &mut buf);
            }
            Some(p) => {
                let known = usize::from(code) < dict.len();
                if !known && usize::from(code) != dict.len() {
                    return Err("GIF data not valid".into());
                }
                let first = if known { first_of(&dict, code) } else { first_of(&dict, p) };
                if dict.len() < 4096 {
                    let len = dict[usize::from(p)].2.saturating_add(1);
                    dict.push((p, first, len));
                }
                emit(&dict, code, &mut buf);
                if dict.len() == (1 << size) && size < 12 {
                    size += 1;
                }
            }
        }
        out.extend_from_slice(&buf[..buf.len().min(want - out.len())]);
        prev = Some(code);
    }
    out.resize(want, 0);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: &[u8], data: &[u8]) -> Vec<u8> {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(kind);
        c.extend_from_slice(data);
        c.extend_from_slice(&[0; 4]); // CRC is not checked (the list checked the file's hash).
        c
    }

    /// zlib stored block (no compression) of `raw`.
    fn zstore(raw: &[u8]) -> Vec<u8> {
        let mut z = vec![0x78, 0x01, 1];
        z.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
        z.extend_from_slice(raw);
        z.extend_from_slice(&[0; 4]);
        z
    }

    fn png_file(w: u32, h: u32, depth: u8, color: u8, interlace: u8, raw: &[u8], extra: &[(&[u8], Vec<u8>)]) -> Vec<u8> {
        let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[depth, color, 0, 0, interlace]);
        f.extend(chunk(b"IHDR", &ihdr));
        for (k, d) in extra {
            f.extend(chunk(k, d));
        }
        f.extend(chunk(b"IDAT", &zstore(raw)));
        f.extend(chunk(b"IEND", &[]));
        f
    }

    #[test]
    fn pictures_fit_their_square_and_keep_the_logo_limit_apart() {
        // 300x2 (one stored zlib block holds at most 64 KB): wider than a logo may be.
        let raw: Vec<u8> = (0..2).flat_map(|_| std::iter::once(0).chain([200, 100, 50, 255].repeat(300))).collect();
        let big = png_file(300, 2, 8, 6, 0, &raw, &[]);
        assert!(decode(&big).is_err(), "logos stay at 256 a side");
        let px = decode_picture(&big, 96).unwrap();
        assert_eq!(px.len(), 96 * 96 * 4);
        assert_eq!(&px[47 * 96 * 4..][..4], &[200, 100, 50, 255], "centred row");
        assert_eq!(&px[..4], &[0, 0, 0, 0], "clear above it");
        assert!(decode_picture(&png_file(1025, 1, 8, 6, 0, &[], &[]), 96).is_err(), "over 1024 a side");
        assert!(decode_picture(b"GIF89a", 96).is_err(), "PNG only");
    }

    #[test]
    fn png_rgba_with_filters() {
        // 2x2 RGBA: row 0 filter None, row 1 filter Up (adds the row above).
        let raw = [0, 255, 0, 0, 255, 0, 255, 0, 255, 2, 0, 0, 255, 0, 0, 0, 0, 0];
        let (w, h, px) = png(&png_file(2, 2, 8, 6, 0, &raw, &[])).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(&px[..8], &[255, 0, 0, 255, 0, 255, 0, 255]);
        assert_eq!(&px[8..12], &[255, 0, 255, 255], "Up filter adds the pixel above");
        assert_eq!(&px[12..16], &[0, 255, 0, 255]);
    }

    #[test]
    fn png_palette_two_bit_with_transparency() {
        // 4x1, 2-bit palette: indices 0 1 2 3 in one byte; index 0 is clear.
        let raw = [0, 0b0001_1011];
        let plte = vec![10, 10, 10, 20, 20, 20, 30, 30, 30, 40, 40, 40];
        let (_, _, px) = png(&png_file(4, 1, 2, 3, 0, &raw, &[(b"PLTE", plte), (b"tRNS", vec![0])])).unwrap();
        assert_eq!(px, [10, 10, 10, 0, 20, 20, 20, 255, 30, 30, 30, 255, 40, 40, 40, 255]);
    }

    #[test]
    fn png_interlaced_grey_lands_every_pixel() {
        // 3x3 grey, Adam7: passes with pixels are 1 (0,0), 4 (2,0), 5 (0,2) (2,2), 6 (1,0) (1,2),
        // 7 (0,1) (1,1) (2,1). Each pixel's value is its index, so placement is checked.
        let raw = [0, 0, 0, 2, 0, 6, 8, 0, 1, 0, 7, 0, 3, 4, 5];
        let (_, _, px) = png(&png_file(3, 3, 8, 0, 1, &raw, &[])).unwrap();
        let grey: Vec<u8> = px.chunks(4).map(|p| p[0]).collect();
        assert_eq!(grey, [0, 1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn bad_files_are_refused_not_crashed() {
        assert!(decode(b"nope").is_err());
        assert!(decode(&png_file(0, 4, 8, 6, 0, &[], &[])).is_err(), "zero side");
        assert!(decode(&png_file(300, 4, 8, 6, 0, &[], &[])).is_err(), "too wide");
        assert!(decode(&png_file(2, 2, 8, 6, 0, &[0, 1, 2], &[])).is_err(), "data short");
        assert!(decode(&png_file(1, 1, 3, 6, 0, &[0, 0, 0, 0, 0], &[])).is_err(), "bad depth");
        let mut cut = png_file(2, 2, 8, 6, 0, &[0; 18], &[]);
        cut.truncate(30);
        assert!(decode(&cut).is_err());
        assert!(decode(b"GIF89a\x02\x00\x02\x00\x00\x00\x00\x2c").is_err());
    }

    /// A 2x2 GIF with two frames (red, then green over the left column with index 0 clear).
    fn two_frame_gif() -> Vec<u8> {
        let mut g = b"GIF89a".to_vec();
        g.extend_from_slice(&[2, 0, 2, 0, 0x80, 0, 0]); // global table of 2 colours
        g.extend_from_slice(&[0, 0, 0, 255, 0, 0]); // 0 black, 1 red
        // Frame 1: GCE delay 5 (50 ms), all red. LZW min 2: clear(4) 1 1 1 1 eoi(5).
        g.extend_from_slice(&[0x21, 0xF9, 4, 0, 5, 0, 0, 0]);
        g.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0]);
        g.extend_from_slice(&[2, 2, 140, 83, 0]);
        // Frame 2: local table (0 clear, 1 green), left column 1x2 green.
        g.extend_from_slice(&[0x21, 0xF9, 4, 1, 7, 0, 0, 0]);
        g.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 2, 0, 0x80]);
        g.extend_from_slice(&[0, 0, 0, 0, 255, 0]);
        g.extend_from_slice(&[2, 2, 76, 10, 0]);
        g.push(0x3B);
        g
    }

    #[test]
    fn gif_frames_composite_with_their_delays() {
        let frames = gif(&two_frame_gif()).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].3, 50);
        assert_eq!(frames[1].3, 70);
        assert!(frames[0].2.chunks(4).all(|p| p == [255, 0, 0, 255]), "{:?}", frames[0].2);
        let f = &frames[1].2;
        assert_eq!(&f[0..4], &[0, 255, 0, 255], "new pixel");
        assert_eq!(&f[4..8], &[255, 0, 0, 255], "kept from the frame before");
        let out = decode(&two_frame_gif()).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].rgba.len(), LOGO_PX * LOGO_PX * 4);
        assert_eq!(&out[0].rgba[(32 * LOGO_PX + 32) * 4..][..4], &[255, 0, 0, 255], "scaled to fill");
    }

    /// Standard GIF LZW encoder: the code size grows one code after the table reaches
    /// `1 << size` (decoders lag one entry behind); checked against Pillow's GIFs.
    fn encode(idx: &[u8], m: u8) -> Vec<u8> {
        use std::collections::HashMap;
        let (clear, eoi) = (1u16 << m, (1u16 << m) + 1);
        let fresh = || (0..clear).map(|i| (vec![i as u8], i)).collect::<HashMap<Vec<u8>, u16>>();
        let (mut d, mut next, mut size) = (fresh(), eoi + 1, u32::from(m) + 1);
        let mut codes = vec![(clear, size)];
        let mut w: Vec<u8> = Vec::new();
        for &c in idx {
            let mut wc = w.clone();
            wc.push(c);
            if d.contains_key(&wc) {
                w = wc;
                continue;
            }
            codes.push((d[&w], size));
            if next < 4096 {
                d.insert(wc, next);
                next += 1;
                if u32::from(next) == (1 << size) + 1 && size < 12 {
                    size += 1;
                }
            } else {
                codes.push((clear, size));
                (d, next, size) = (fresh(), eoi + 1, u32::from(m) + 1);
            }
            w = vec![c];
        }
        codes.push((d[&w], size));
        codes.push((eoi, size));
        let mut out = vec![0u8; codes.iter().map(|c| c.1 as usize).sum::<usize>().div_ceil(8)];
        let mut bit = 0;
        for (c, s) in codes {
            for k in 0..s as usize {
                out[(bit + k) / 8] |= (((c >> k) & 1) as u8) << ((bit + k) % 8);
            }
            bit += s as usize;
        }
        out
    }

    #[test]
    fn lzw_round_trips_up_to_twelve_bit_codes() {
        let mut seed = 7u32;
        for m in [2u8, 4, 8] {
            let idx: Vec<u8> = (0..60_000)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    ((seed >> 16) % (1 << m)) as u8 / if m == 8 { 16 } else { 1 }
                })
                .collect();
            assert_eq!(lzw(&encode(&idx, m), m, idx.len()).unwrap(), idx, "min code {m}");
        }
        assert!(lzw(&[0xFF; 4], 9, 4).is_err(), "code size above 8");
    }

    #[test]
    fn long_gifs_keep_at_most_36_frames_and_the_whole_time() {
        let frames: Vec<Raw> = (0..100).map(|i| (1, 1, vec![i as u8, 0, 0, 255], 40)).collect();
        let t = thin(frames);
        assert_eq!(t.len(), 34, "every 3rd of 100");
        assert_eq!(t.iter().map(|f| f.3).sum::<u32>(), 4000);
    }
}



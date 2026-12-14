// SPDX-License-Identifier: GPL-3.0-or-later
//! `/moneyscan <amount>` (0.20.0 study): where the game keeps the story wallet.
//!
//! The wallet is not `PED_MONEY` (a 16-bit loot amount on the ped) and no game code reads an
//! item quantity with a fixed id, so the place is found the way memory tools do it: the first
//! scan keeps every place holding the amount shown in the game (dollars or cents, 32 or 64 bit,
//! or a float), each next scan keeps only those holding the new amount. Writable memory only,
//! read through `ReadProcessMemory` (a page freed mid-scan is a failed read, not a crash), on
//! its own thread, with a time and size limit. Results go to the log; nothing is written.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How a candidate holds the amount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    I32Dollars,
    I32Cents,
    I64Dollars,
    I64Cents,
    F32Dollars,
}

/// Most places kept between scans (the first scan of a common number finds many).
pub const MAX_CANDIDATES: usize = 2_000_000;
/// The first scan gives up after this long or this much memory.
pub const MAX_SCAN_TIME: Duration = Duration::from_secs(90);
pub const MAX_SCAN_BYTES: u64 = 24 << 30;
/// Places listed one by one in the log once this few are left.
pub const LIST_AT: usize = 40;

static CANDIDATES: Mutex<Vec<(usize, Kind)>> = Mutex::new(Vec::new());
static BUSY: AtomicBool = AtomicBool::new(false);

/// What `bytes` (8 at `addr`, 4-aligned) hold that equals `amount`, in each form.
pub fn kinds_at(bytes: [u8; 8], amount: i64) -> impl Iterator<Item = Kind> {
    let i32v = i64::from(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let i64v = i64::from_le_bytes(bytes);
    let f32v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let cents = amount.saturating_mul(100);
    [
        (i32v == amount, Kind::I32Dollars),
        (amount != 0 && i32v == cents, Kind::I32Cents),
        (i64v == amount && i64v > i64::from(u32::MAX), Kind::I64Dollars),
        (amount != 0 && i64v == cents && i64v > i64::from(u32::MAX), Kind::I64Cents),
        (amount != 0 && f32v == amount as f32, Kind::F32Dollars),
    ]
    .into_iter()
    .filter_map(|(hit, k)| hit.then_some(k))
}

/// Whether the place still holds `amount` in its form.
pub fn still_holds(bytes: [u8; 8], kind: Kind, amount: i64) -> bool {
    let i32v = i64::from(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let i64v = i64::from_le_bytes(bytes);
    match kind {
        Kind::I32Dollars => i32v == amount,
        Kind::I32Cents => i32v == amount.saturating_mul(100),
        Kind::I64Dollars => i64v == amount,
        Kind::I64Cents => i64v == amount.saturating_mul(100),
        Kind::F32Dollars => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == amount as f32,
    }
}

/// Starts a scan for `amount` (`None`: forget the candidates). `say` gets each result line.
pub fn run(amount: Option<i64>, say: impl Fn(String) + Send + 'static) {
    let Some(amount) = amount else {
        CANDIDATES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        say("[moneyscan] forgotten: the next scan starts over".into());
        return;
    };
    if amount <= 0 {
        say("[moneyscan] 0 or less is in too many places: buy or earn something first, then scan the amount shown".into());
        return;
    }
    if BUSY.swap(true, Ordering::AcqRel) {
        say("[moneyscan] a scan is still running".into());
        return;
    }
    let spawned = std::thread::Builder::new().name("vl-moneyscan".into()).spawn(move || {
        let t = Instant::now();
        let mut c = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
        if c.is_empty() {
            let (scanned, stopped) = first_scan(amount, &mut c);
            say(format!(
                "[moneyscan] first scan for {amount}: {} places in {} MB ({} ms){}",
                c.len(),
                scanned >> 20,
                t.elapsed().as_millis(),
                stopped.map_or(String::new(), |why| format!(", stopped early: {why}"))
            ));
            // Too many: a partial list would miss the wallet, so the next scan starts over.
            if c.len() >= MAX_CANDIDATES {
                c.clear();
                say("[moneyscan] list dropped: scan again after the amount changes".into());
            }
        } else {
            let before = c.len();
            c.retain(|&(a, k)| read8(a).is_some_and(|b| still_holds(b, k, amount)));
            say(format!("[moneyscan] next scan for {amount}: {before} -> {} places ({} ms)", c.len(), t.elapsed().as_millis()));
            if c.is_empty() {
                say("[moneyscan] none left: the next scan starts over".into());
            }
        }
        if c.len() <= LIST_AT {
            for &(a, k) in c.iter() {
                say(format!("[moneyscan]   {a:#x} {k:?} {}", region_note(a)));
            }
        }
        drop(c);
        BUSY.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::Release);
    }
}

#[cfg(windows)]
fn read8(addr: usize) -> Option<[u8; 8]> {
    let mut b = [0u8; 8];
    read_into(addr, &mut b).then_some(b)
}

#[cfg(windows)]
fn read_into(addr: usize, buf: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut got = 0usize;
    // SAFETY: reads our own process into `buf`; a bad address fails the call instead of faulting.
    unsafe { ReadProcessMemory(GetCurrentProcess(), addr as *const _, buf.as_mut_ptr().cast(), buf.len(), &mut got) != 0 && got == buf.len() }
}

/// Every writable committed region, 1 MB at a time.
#[cfg(windows)]
fn first_scan(amount: i64, out: &mut Vec<(usize, Kind)>) -> (u64, Option<&'static str>) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_NOCACHE, PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualQuery,
    };
    // Every form of the amount has one of these as its low 4 bytes (i64 forms only above 4 billion).
    let cents = amount.saturating_mul(100);
    let lows = [amount as u32, cents as u32, (amount as f32).to_bits()];
    let start = Instant::now();
    let mut scanned = 0u64;
    let mut cur = 0x10000usize;
    let mut buf = vec![0u8; 1 << 20];
    // SAFETY: MEMORY_BASIC_INFORMATION is plain data.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
    while cur < 0x7FFF_FFFF_0000 {
        // SAFETY: VirtualQuery only fills `mbi`.
        if unsafe { VirtualQuery(cur as *const _, &mut mbi, core::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 || mbi.RegionSize == 0 {
            break;
        }
        let (base, size) = (mbi.BaseAddress as usize, mbi.RegionSize);
        // Graphics memory (write-combined, uncached, mapped files) is slow to read and never holds the wallet.
        let writable = mbi.State == MEM_COMMIT
            && mbi.Type != MEM_MAPPED
            && mbi.Protect & (PAGE_GUARD | PAGE_NOCACHE | PAGE_WRITECOMBINE) == 0
            && mbi.Protect & (PAGE_READWRITE | PAGE_EXECUTE_READWRITE) != 0;
        if writable {
            let mut off = 0usize;
            while off < size {
                if start.elapsed() > MAX_SCAN_TIME {
                    return (scanned, Some("time limit"));
                }
                if scanned > MAX_SCAN_BYTES {
                    return (scanned, Some("size limit"));
                }
                let n = (size - off).min(buf.len());
                if read_into(base + off, &mut buf[..n]) {
                    scanned += n as u64;
                    let mut i = 0usize;
                    while i + 8 <= n {
                        let low = u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
                        if !lows.contains(&low) {
                            i += 4;
                            continue;
                        }
                        let b: [u8; 8] = buf[i..i + 8].try_into().unwrap_or_default();
                        for k in kinds_at(b, amount) {
                            if out.len() >= MAX_CANDIDATES {
                                return (scanned, Some("too many places: scan again with an amount that is less common"));
                            }
                            out.push((base + off + i, k));
                        }
                        i += 4;
                    }
                }
                off += n;
            }
        }
        cur = base.saturating_add(size);
    }
    (scanned, None)
}

/// Which module a place is in (`game+0x..` for the exe's own data), or "heap".
#[cfg(windows)]
fn region_note(addr: usize) -> String {
    use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: MEMORY_BASIC_INFORMATION is plain data; VirtualQuery only fills it.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
    if unsafe { VirtualQuery(addr as *const _, &mut mbi, core::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return "?".into();
    }
    if mbi.Type == MEM_IMAGE {
        format!("in a module: base {:#x} +{:#x}", mbi.AllocationBase as usize, addr - mbi.AllocationBase as usize)
    } else {
        format!("heap block {:#x} +{:#x}", mbi.AllocationBase as usize, addr - mbi.AllocationBase as usize)
    }
}

#[cfg(not(windows))]
fn read8(_: usize) -> Option<[u8; 8]> {
    None
}
#[cfg(not(windows))]
fn first_scan(_: i64, _: &mut Vec<(usize, Kind)>) -> (u64, Option<&'static str>) {
    (0, Some("Windows only"))
}
#[cfg(not(windows))]
fn region_note(_: usize) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_of_the_amount_is_found_and_checked_again() {
        let mut b = [0u8; 8];
        b[..4].copy_from_slice(&1234i32.to_le_bytes());
        // A small 64-bit number is the same bytes as the 32-bit one: counted once.
        assert_eq!(kinds_at(b, 1234).collect::<Vec<_>>(), vec![Kind::I32Dollars]);
        b[..4].copy_from_slice(&123_400i32.to_le_bytes());
        assert_eq!(kinds_at(b, 1234).collect::<Vec<_>>(), vec![Kind::I32Cents]);
        b[..4].copy_from_slice(&1234.0f32.to_le_bytes());
        assert_eq!(kinds_at(b, 1234).collect::<Vec<_>>(), vec![Kind::F32Dollars]);
        assert!(still_holds(b, Kind::F32Dollars, 1234));
        assert!(!still_holds(b, Kind::F32Dollars, 1000));
        assert_eq!(kinds_at(5_000_000_000i64.to_le_bytes(), 5_000_000_000).collect::<Vec<_>>(), vec![Kind::I64Dollars]);
    }
}

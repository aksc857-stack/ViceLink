// SPDX-License-Identifier: GPL-3.0-or-later
//! Crash proof in `ViceLink.log` (0.20.0).
//!
//! A vectored handler runs before frame-based SEH, even last in the vectored chain, so it also
//! sees faults the game or the emulator handle themselves (try/except, guard pages, write
//! watches). It therefore only RECORDS the latest access violation (registers, address, thread)
//! in a fixed slot: no file I/O, and it always returns `EXCEPTION_CONTINUE_SEARCH`.
//!
//! The log is written only when the process really goes down:
//! 1. **Unhandled exception filter** (chained: the previous filter is still called and its answer
//!    returned). Runs only for an exception no handler took, so the `[crash]` lines are a real
//!    crash: code, address as `module+offset`, registers, our last 64 deletes
//!    ([`vicelink_game::destroy_log`]) and a short stack walk.
//! 2. **Process exit** (`DLL_PROCESS_DETACH` while the process ends) when the filter did not run
//!    (another mod replaced it, or the host ends the process from its own handler) and an access
//!    violation was recorded in the last [`EXIT_NOTE_WINDOW`]. Those lines are `[fault]` and say
//!    plainly that the fault may have been handled: we cannot tell.
//!
//! Neither path runs if the process is killed outright (`TerminateProcess`); then nothing is
//! written. Only module file names are written, never folders. Fixed buffers, no allocation.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// A recorded fault this recent at process exit is written (marked "may have been handled").
pub const EXIT_NOTE_WINDOW_MS: u64 = 30_000;

/// The latest access violation the vectored handler saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AvRecord {
    pub rip: u64,
    /// 0 read, 1 write, 8 execute, `u64::MAX` unknown.
    pub access: u64,
    pub target: u64,
    pub thread: u32,
    /// rax rbx rcx rdx rsi rdi rbp rsp r8..r15.
    pub regs: [u64; 16],
    /// Milliseconds on this module's clock ([`clock_ms`]).
    pub at_ms: u64,
}

/// One-record slot, written from any thread without waiting: a writer that finds it busy only
/// counts the fault. Read with [`AvSlot::snapshot`].
pub struct AvSlot {
    busy: AtomicBool,
    has: AtomicBool,
    seen: AtomicU64,
    rec: UnsafeCell<AvRecord>,
}

// SAFETY: `rec` is only touched by the holder of `busy`.
unsafe impl Sync for AvSlot {}

impl AvSlot {
    pub const fn new() -> Self {
        Self {
            busy: AtomicBool::new(false),
            has: AtomicBool::new(false),
            seen: AtomicU64::new(0),
            rec: UnsafeCell::new(AvRecord { rip: 0, access: 0, target: 0, thread: 0, regs: [0; 16], at_ms: 0 }),
        }
    }

    pub fn record(&self, r: AvRecord) {
        self.seen.fetch_add(1, Ordering::Relaxed);
        if self.busy.swap(true, Ordering::Acquire) {
            return;
        }
        // SAFETY: we hold `busy`.
        unsafe { *self.rec.get() = r };
        self.has.store(true, Ordering::Release);
        self.busy.store(false, Ordering::Release);
    }

    /// The latest record and how many faults were seen in all; `None` when empty or busy.
    pub fn snapshot(&self) -> Option<(AvRecord, u64)> {
        if self.busy.swap(true, Ordering::Acquire) {
            return None;
        }
        // SAFETY: we hold `busy`.
        let r = self.has.load(Ordering::Acquire).then(|| unsafe { *self.rec.get() });
        self.busy.store(false, Ordering::Release);
        r.map(|r| (r, self.seen.load(Ordering::Relaxed)))
    }
}

impl Default for AvSlot {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a fault recorded at `at_ms` is worth noting at an exit at `now_ms`.
pub fn note_at_exit(at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(at_ms) <= EXIT_NOTE_WINDOW_MS
}

fn access_name(access: u64) -> &'static str {
    match access {
        0 => "read",
        1 => "write",
        8 => "execute",
        _ => "?",
    }
}

/// Writes the exit note for `r` (`where_` names the code address). Never says "crash".
pub fn write_exit_note(out: &mut impl core::fmt::Write, r: &AvRecord, seen: u64, now_ms: u64, where_: &dyn Fn(&mut dyn core::fmt::Write, u64)) {
    let _ = write!(
        out,
        "\r\n[fault] the process is ending; last access violation seen {} ms before ({seen} seen this run). It MAY HAVE BEEN HANDLED: this alone does not show what ended the game.\r\n[fault] {} of {:#x} on thread {} at ",
        now_ms.saturating_sub(r.at_ms),
        access_name(r.access),
        r.target,
        r.thread
    );
    where_(out, r.rip);
    let g = &r.regs;
    let _ = write!(
        out,
        "\r\n[fault] rax={:#x} rbx={:#x} rcx={:#x} rdx={:#x} rsi={:#x} rdi={:#x} rbp={:#x} rsp={:#x}\r\n[fault] r8={:#x} r9={:#x} r10={:#x} r11={:#x} r12={:#x} r13={:#x} r14={:#x} r15={:#x}\r\n",
        g[0], g[1], g[2], g[3], g[4], g[5], g[6], g[7], g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
    );
}

static CLOCK_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn clock_ms() -> u64 {
    CLOCK_START.get().map_or(0, |s| s.elapsed().as_millis() as u64)
}

static LAST_AV: AvSlot = AvSlot::new();

#[cfg(all(windows, target_arch = "x86_64"))]
mod imp {
    use core::fmt::Write as _;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use windows_sys::Win32::Foundation::{CloseHandle, EXCEPTION_ACCESS_VIOLATION, HMODULE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS, WriteFile,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, CONTEXT, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        RtlLookupFunctionEntry, RtlVirtualUnwind, SetUnhandledExceptionFilter, UNW_FLAG_NHANDLER,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;

    use super::{AvRecord, LAST_AV, clock_ms};
    use vicelink_game::destroy_log;

    const STACK_FRAMES: usize = 24;

    type Filter = unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32;

    static PATH: OnceLock<Vec<u16>> = OnceLock::new();
    static VEH: AtomicUsize = AtomicUsize::new(0);
    static PREV_FILTER: AtomicUsize = AtomicUsize::new(0);
    static FILTER_SET: AtomicBool = AtomicBool::new(false);
    /// Something was written (the crash report or the exit note): once per process.
    static WRITTEN: AtomicBool = AtomicBool::new(false);

    /// Fixed-size text buffer: writes past the end are cut, never allocated.
    pub(super) struct Buf {
        b: [u8; 8192],
        n: usize,
    }

    impl Buf {
        fn new() -> Self {
            Self { b: [0; 8192], n: 0 }
        }
    }

    impl core::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let k = s.len().min(self.b.len() - self.n);
            self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]);
            self.n += k;
            Ok(())
        }
    }

    pub fn install(log_path: &Path) -> bool {
        let _ = super::CLOCK_START.set(std::time::Instant::now());
        let _ = PATH.set(log_path.as_os_str().encode_wide().chain(Some(0)).collect());
        if VEH.load(Ordering::Acquire) == 0 {
            // SAFETY: `record_only` has the PVECTORED_EXCEPTION_HANDLER signature; First = 0: last.
            let h = unsafe { AddVectoredExceptionHandler(0, Some(record_only)) };
            VEH.store(h as usize, Ordering::Release);
        }
        if !FILTER_SET.swap(true, Ordering::AcqRel) {
            // SAFETY: plain filter swap; the previous one is kept and chained.
            let prev = unsafe { SetUnhandledExceptionFilter(Some(unhandled)) };
            PREV_FILTER.store(prev.map_or(0, |f| f as usize), Ordering::Release);
        }
        VEH.load(Ordering::Acquire) != 0
    }

    pub fn uninstall() {
        let h = VEH.swap(0, Ordering::AcqRel);
        if h != 0 {
            // SAFETY: `h` came from AddVectoredExceptionHandler and is removed once.
            unsafe { RemoveVectoredExceptionHandler(h as *mut core::ffi::c_void) };
        }
        if FILTER_SET.swap(false, Ordering::AcqRel) {
            let prev = PREV_FILTER.swap(0, Ordering::AcqRel);
            // SAFETY: restores the filter we replaced (a transmute of a value we stored from one).
            unsafe {
                let prev: Option<Filter> = (prev != 0).then(|| core::mem::transmute::<usize, Filter>(prev));
                let cur = SetUnhandledExceptionFilter(prev);
                if cur.map(|f| f as usize) != Some(unhandled as Filter as usize) {
                    // Someone set a filter after ours: theirs stays.
                    SetUnhandledExceptionFilter(cur);
                }
            }
        }
    }

    /// Records the access violation; never writes, never handles.
    pub(super) unsafe extern "system" fn record_only(ep: *mut EXCEPTION_POINTERS) -> i32 {
        if ep.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: the OS passes valid pointers for the exception being dispatched.
        let (rec, ctx) = unsafe { ((*ep).ExceptionRecord, (*ep).ContextRecord) };
        if rec.is_null() || ctx.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (code, params, info) = unsafe { ((*rec).ExceptionCode, (*rec).NumberParameters, (*rec).ExceptionInformation) };
        let c = unsafe { &*ctx };
        if code != EXCEPTION_ACCESS_VIOLATION || vicelink_game::mem::is_probe_rip(c.Rip as usize) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        LAST_AV.record(AvRecord {
            rip: c.Rip,
            access: if params >= 2 { info[0] as u64 } else { u64::MAX },
            target: if params >= 2 { info[1] as u64 } else { 0 },
            // SAFETY: no arguments.
            thread: unsafe { GetCurrentThreadId() },
            regs: [c.Rax, c.Rbx, c.Rcx, c.Rdx, c.Rsi, c.Rdi, c.Rbp, c.Rsp, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15],
            at_ms: clock_ms(),
        });
        EXCEPTION_CONTINUE_SEARCH
    }

    /// Unhandled exception: no handler took it, the process is going down. Writes once, then
    /// hands over to the filter we replaced.
    unsafe extern "system" fn unhandled(ep: *const EXCEPTION_POINTERS) -> i32 {
        if !ep.is_null() && !WRITTEN.swap(true, Ordering::AcqRel) {
            // SAFETY: valid pointers from the OS for the exception being dispatched.
            let (rec, ctx) = unsafe { ((*ep).ExceptionRecord, (*ep).ContextRecord) };
            if !rec.is_null() && !ctx.is_null() {
                let (code, params, info) = unsafe { ((*rec).ExceptionCode, (*rec).NumberParameters, (*rec).ExceptionInformation) };
                write_crash(unsafe { &*ctx }, code as u32, params, info);
            }
        }
        let prev = PREV_FILTER.load(Ordering::Acquire);
        if prev != 0 {
            // SAFETY: the filter that was set before ours.
            let f: Filter = unsafe { core::mem::transmute::<usize, Filter>(prev) };
            return unsafe { f(ep) };
        }
        EXCEPTION_CONTINUE_SEARCH
    }

    /// `DLL_PROCESS_DETACH` while the process ends: the note, when the filter did not write.
    pub fn on_process_exit() {
        if WRITTEN.load(Ordering::Acquire) {
            return;
        }
        let Some((r, seen)) = LAST_AV.snapshot() else { return };
        let now = clock_ms();
        if !super::note_at_exit(r.at_ms, now) || WRITTEN.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut b = Buf::new();
        super::write_exit_note(&mut b, &r, seen, now, &|o, a| write_where(o, a));
        append(&b.b[..b.n]);
    }

    /// `name+0xoffset` of the module holding `addr` (file name only), or the bare address.
    fn write_where(out: &mut dyn core::fmt::Write, addr: u64) {
        let mut m: HMODULE = core::ptr::null_mut();
        // SAFETY: FROM_ADDRESS takes `addr` as an address inside the module; no refcount change.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                addr as usize as *const u16,
                &mut m,
            )
        };
        if ok == 0 || m.is_null() {
            let _ = write!(out, "{addr:#x}");
            return;
        }
        let mut w = [0u16; 260];
        // SAFETY: fixed buffer of 260 u16.
        let n = unsafe { GetModuleFileNameW(m, w.as_mut_ptr(), w.len() as u32) } as usize;
        let full = &w[..n.min(w.len())];
        let name = full.rsplit(|&c| c == u16::from(b'\\') || c == u16::from(b'/')).next().unwrap_or(full);
        for c in char::decode_utf16(name.iter().copied()) {
            let _ = out.write_char(c.unwrap_or('?'));
        }
        let _ = write!(out, "+{:#x}", addr.wrapping_sub(m as u64));
    }

    fn append(bytes: &[u8]) {
        let Some(path) = PATH.get() else { return };
        // SAFETY: NUL-terminated wide path prepared at install; plain append handle.
        unsafe {
            let h = CreateFileW(
                path.as_ptr(),
                FILE_APPEND_DATA,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                core::ptr::null(),
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return;
            }
            let mut written = 0u32;
            WriteFile(h, bytes.as_ptr(), bytes.len() as u32, &mut written, core::ptr::null_mut());
            CloseHandle(h);
        }
    }

    fn write_crash(c: &CONTEXT, code: u32, params: u32, info: [usize; 15]) {
        let mut b = Buf::new();
        let _ = write!(b, "\r\n[crash] unhandled exception {code:#010x} (no handler took it; the game is going down) at ");
        write_where(&mut b, c.Rip);
        if code == EXCEPTION_ACCESS_VIOLATION as u32 && params >= 2 {
            let _ = write!(b, ": {} of {:#x}", super::access_name(info[0] as u64), info[1]);
        }
        // SAFETY: no arguments.
        let _ = write!(b, " on thread {}", unsafe { GetCurrentThreadId() });
        let _ = write!(
            b,
            "\r\n[crash] rax={:#x} rbx={:#x} rcx={:#x} rdx={:#x} rsi={:#x} rdi={:#x} rbp={:#x} rsp={:#x}\r\n[crash] r8={:#x} r9={:#x} r10={:#x} r11={:#x} r12={:#x} r13={:#x} r14={:#x} r15={:#x} rip={:#x} eflags={:#x}\r\n",
            c.Rax, c.Rbx, c.Rcx, c.Rdx, c.Rsi, c.Rdi, c.Rbp, c.Rsp, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15, c.Rip, c.EFlags
        );
        match destroy_log::try_snapshot() {
            Some((entries, n, now_ms)) => {
                let _ = write!(b, "[crash] our last {n} entity deletes (newest last, ms before the crash):\r\n");
                for e in &entries[..n] {
                    let _ = write!(
                        b,
                        "[crash]   -{} ms {:?} {:#x} id={:#x} occupants={} ({})\r\n",
                        now_ms.saturating_sub(e.at_ms),
                        e.kind,
                        e.ptr,
                        e.entity_id,
                        e.occupants,
                        e.reason
                    );
                }
            }
            None => {
                let _ = b.write_str("[crash] delete ring busy (the crash may be inside a delete of ours)\r\n");
            }
        }
        // What is known so far goes out before the stack walk (which reads a maybe-broken stack).
        append(&b.b[..b.n]);

        let mut s = Buf::new();
        let _ = s.write_str("[crash] stack:");
        let mut c = *c;
        for _ in 0..STACK_FRAMES {
            if c.Rip == 0 {
                break;
            }
            let _ = s.write_str(" ");
            write_where(&mut s, c.Rip);
            let rsp_before = c.Rsp;
            let mut image_base = 0u64;
            // SAFETY: lookup of the unwind info for an address; null history table is allowed.
            let fe = unsafe { RtlLookupFunctionEntry(c.Rip, &mut image_base, core::ptr::null_mut()) };
            if fe.is_null() {
                // Leaf function: the return address is at rsp (read through the probe).
                let Some(ret) = vicelink_game::mem::veh_read::<u64>(c.Rsp as usize) else { break };
                c.Rip = ret;
                c.Rsp = c.Rsp.wrapping_add(8);
            } else {
                let mut handler_data = core::ptr::null_mut();
                let mut frame = 0u64;
                // SAFETY: unwinds `c` one frame with the function entry just looked up.
                unsafe {
                    RtlVirtualUnwind(UNW_FLAG_NHANDLER, image_base, c.Rip, fe, &mut c, &mut handler_data, &mut frame, core::ptr::null_mut());
                }
            }
            if c.Rsp <= rsp_before {
                break; // a broken frame: stop rather than walk in circles
            }
        }
        let _ = s.write_str("\r\n");
        append(&s.b[..s.n]);

        // diag: where the game thread was (open steps) and its last breadcrumbs; lock-free reads.
        let mut d = Buf::new();
        let _ = d.write_str("[crash] ");
        let _ = crate::diag::write_breadcrumbs(&mut d);
        append(&d.b[..d.n]);
    }
}

/// Installs the recorder and the unhandled exception filter (appends to `log_path`).
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn install(log_path: &std::path::Path) -> bool {
    imp::install(log_path)
}

/// Removes both (dynamic unload).
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn uninstall() {
    imp::uninstall();
}

/// `DLL_PROCESS_DETACH` with the process ending: writes the "may have been handled" note when
/// the unhandled filter did not run and a fault was seen in the last [`EXIT_NOTE_WINDOW_MS`].
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn on_process_exit() {
    imp::on_process_exit();
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn install(_log_path: &std::path::Path) -> bool {
    false
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn uninstall() {}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn on_process_exit() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slot_keeps_the_latest_and_counts_every_fault() {
        let s = AvSlot::new();
        assert!(s.snapshot().is_none());
        s.record(AvRecord { rip: 1, ..AvRecord::default() });
        s.record(AvRecord { rip: 2, ..AvRecord::default() });
        assert_eq!(s.snapshot().map(|(r, n)| (r.rip, n)), Some((2, 2)));
        // A writer that finds it busy is still counted.
        s.busy.store(true, Ordering::Release);
        s.record(AvRecord { rip: 3, ..AvRecord::default() });
        assert!(s.snapshot().is_none(), "busy: no waiting");
        s.busy.store(false, Ordering::Release);
        assert_eq!(s.snapshot().map(|(r, n)| (r.rip, n)), Some((2, 3)));
    }

    #[test]
    fn the_exit_note_is_only_for_a_recent_fault_and_never_says_crash() {
        assert!(note_at_exit(1_000, 1_000 + EXIT_NOTE_WINDOW_MS));
        assert!(!note_at_exit(1_000, 1_001 + EXIT_NOTE_WINDOW_MS));
        let mut out = String::new();
        let r = AvRecord { rip: 0x1234, access: 1, target: 0x10, thread: 7, ..AvRecord::default() };
        write_exit_note(&mut out, &r, 3, 500, &|o, a| {
            let _ = write!(o, "{a:#x}");
        });
        assert!(out.contains("MAY HAVE BEEN HANDLED"));
        assert!(out.contains("write of 0x10 on thread 7 at 0x1234"));
        assert!(!out.to_lowercase().contains("crash"));
    }

    /// The vectored handler only records: called with a fake access violation it returns
    /// CONTINUE_SEARCH and fills the slot; nothing is written (no path is set in tests).
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn the_vectored_handler_records_and_passes_the_fault_on() {
        use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
        use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, EXCEPTION_RECORD};
        // SAFETY: plain data, zero is valid.
        let mut rec: EXCEPTION_RECORD = unsafe { core::mem::zeroed() };
        rec.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        rec.NumberParameters = 2;
        rec.ExceptionInformation[0] = 0;
        rec.ExceptionInformation[1] = 0xdead;
        let mut ctx: Box<CONTEXT> = Box::new(unsafe { core::mem::zeroed() });
        ctx.Rip = 0x5555_0000;
        ctx.Rax = 42;
        let mut ep = EXCEPTION_POINTERS { ExceptionRecord: &mut rec, ContextRecord: &mut *ctx };
        let before = LAST_AV.snapshot().map_or(0, |(_, n)| n);
        // SAFETY: valid pointers to the fake exception above.
        let r = unsafe { imp::record_only(&mut ep) };
        assert_eq!(r, EXCEPTION_CONTINUE_SEARCH);
        let (got, n) = LAST_AV.snapshot().unwrap();
        assert_eq!(n, before + 1);
        assert_eq!((got.rip, got.target, got.access, got.regs[0]), (0x5555_0000, 0xdead, 0, 42));
        // Not an access violation: not recorded.
        unsafe { (*ep.ExceptionRecord).ExceptionCode = 0x8000_0003u32 as i32 };
        let r = unsafe { imp::record_only(&mut ep) };
        assert_eq!(r, EXCEPTION_CONTINUE_SEARCH);
        assert_eq!(LAST_AV.snapshot().unwrap().1, n);
    }
}

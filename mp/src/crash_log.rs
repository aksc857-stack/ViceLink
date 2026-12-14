// SPDX-License-Identifier: GPL-3.0-or-later
//! Crash proof in `ViceLink.log` (0.20.0).
//!
//! A vectored exception handler added LAST in the chain (`First = 0`, after the probe handler of
//! `vicelink_game::mem` and any runtime handler that services its own faults). On the first
//! access violation that reaches it and is not one of our memory probes it appends, once:
//! the code, the faulting address and access, where it happened as `module+offset`, the
//! registers, the last 64 entity deletes we asked for ([`vicelink_game::destroy_log`]) and a
//! short stack walk (`RtlLookupFunctionEntry` / `RtlVirtualUnwind`). It then returns
//! `EXCEPTION_CONTINUE_SEARCH`: the exception goes on exactly as before (the game's handlers or
//! the crash itself), nothing is swallowed.
//!
//! Complementary to other mods' hang dumps (the game's 30 s watchdog stalls): this covers a
//! fault. It writes with fixed stack buffers and `WriteFile` on a path prepared at install (no
//! allocation while the process is falling over). Only module file names are written, never a
//! folder (which could hold a user name). Being a vectored handler it sees first-chance faults:
//! an access violation the game itself would catch later would still be logged (once), so the
//! line says "reached the last handler", not "crashed".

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
        RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW,
    };

    use vicelink_game::destroy_log;

    const STACK_FRAMES: usize = 24;

    static PATH: OnceLock<Vec<u16>> = OnceLock::new();
    static HANDLE: AtomicUsize = AtomicUsize::new(0);
    static FIRED: AtomicBool = AtomicBool::new(false);

    /// Fixed-size text buffer: writes past the end are cut, never allocated.
    struct Buf {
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
        if HANDLE.load(Ordering::Acquire) != 0 {
            return true;
        }
        let _ = PATH.set(log_path.as_os_str().encode_wide().chain(Some(0)).collect());
        // SAFETY: `handler` has the PVECTORED_EXCEPTION_HANDLER signature; First = 0: last.
        let h = unsafe { AddVectoredExceptionHandler(0, Some(handler)) };
        HANDLE.store(h as usize, Ordering::Release);
        !h.is_null()
    }

    pub fn uninstall() {
        let h = HANDLE.swap(0, Ordering::AcqRel);
        if h != 0 {
            // SAFETY: `h` came from AddVectoredExceptionHandler and is removed once.
            unsafe { RemoveVectoredExceptionHandler(h as *mut core::ffi::c_void) };
        }
    }

    /// `name+0xoffset` of the module holding `addr` (file name only), or the bare address.
    fn write_where(out: &mut Buf, addr: u64) {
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

    unsafe extern "system" fn handler(ep: *mut EXCEPTION_POINTERS) -> i32 {
        if ep.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: the OS passes valid pointers for the exception being dispatched.
        let (rec, ctx) = unsafe { ((*ep).ExceptionRecord, (*ep).ContextRecord) };
        if rec.is_null() || ctx.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (code, params, info) = unsafe { ((*rec).ExceptionCode, (*rec).NumberParameters, (*rec).ExceptionInformation) };
        let c: CONTEXT = unsafe { *ctx };
        if code != EXCEPTION_ACCESS_VIOLATION || vicelink_game::mem::is_probe_rip(c.Rip as usize) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if FIRED.swap(true, Ordering::AcqRel) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        write_report(&c, params, info);
        EXCEPTION_CONTINUE_SEARCH
    }

    fn write_report(c: &CONTEXT, params: u32, info: [usize; 15]) {
        let mut b = Buf::new();
        let access = match (params >= 2).then_some(info[0]) {
            Some(0) => "read",
            Some(1) => "write",
            Some(8) => "execute",
            _ => "?",
        };
        let _ = write!(
            b,
            "\r\n[crash] access violation (0xC0000005) reached the last exception handler: {access} of {:#x} at ",
            if params >= 2 { info[1] } else { 0 }
        );
        write_where(&mut b, c.Rip);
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
    }
}

/// Installs the crash logger (once; appends to `log_path`). `false` when Windows refused.
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn install(log_path: &std::path::Path) -> bool {
    imp::install(log_path)
}

/// Removes it (DLL shutdown).
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn uninstall() {
    imp::uninstall();
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn install(_log_path: &std::path::Path) -> bool {
    false
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn uninstall() {}

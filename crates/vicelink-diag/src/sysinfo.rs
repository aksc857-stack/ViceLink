// SPDX-License-Identifier: GPL-3.0-or-later
//! Facts about the machine for the start header: OS build, CPU, RAM. Read once, cheaply, and
//! nothing personal (no user, machine or network names).

/// `"Windows 11 24H2 (build 26100.2605), x86_64"`, `"Ubuntu 24.04.1 LTS, x86_64"`.
pub fn os_line() -> String {
    format!("{}, {}", os_name(), std::env::consts::ARCH)
}

/// `"AMD Ryzen 7 5800X 8-Core Processor, 16 threads"`.
pub fn cpu_line() -> String {
    let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
    match cpu_name() {
        Some(name) => format!("{}, {threads} threads", name.trim()),
        None => format!("{threads} threads"),
    }
}

/// `"31.9 GB (17.2 GB free)"`, or `"unknown"`.
pub fn ram_line() -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    match ram_bytes() {
        Some((total, free)) => format!("{:.1} GB ({:.1} GB free)", total as f64 / GB, free as f64 / GB),
        None => "unknown".into(),
    }
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A `REG_SZ` value under `HKEY_LOCAL_MACHINE\<subkey>`.
#[cfg(windows)]
pub fn reg_string(subkey: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let (k, v) = (wide(subkey), wide(value));
    let mut buf = [0u16; 512];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: NUL-terminated key/value names; `buf` holds `bytes` bytes.
    let rc = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, k.as_ptr(), v.as_ptr(), RRF_RT_REG_SZ, core::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut bytes)
    };
    if rc != 0 {
        return None;
    }
    let n = (bytes as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').trim().to_owned()).filter(|s| !s.is_empty())
}

/// A `REG_DWORD` value under `HKEY_LOCAL_MACHINE\<subkey>`.
#[cfg(windows)]
pub fn reg_dword(subkey: &str, value: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    let (k, v) = (wide(subkey), wide(value));
    let mut out = 0u32;
    let mut bytes = 4u32;
    // SAFETY: as above, with a 4-byte output.
    let rc = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, k.as_ptr(), v.as_ptr(), RRF_RT_REG_DWORD, core::ptr::null_mut(), (&mut out as *mut u32).cast(), &mut bytes)
    };
    (rc == 0).then_some(out)
}

#[cfg(windows)]
fn os_name() -> String {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let build: u32 = reg_string(KEY, "CurrentBuild").and_then(|b| b.parse().ok()).unwrap_or(0);
    let ubr = reg_dword(KEY, "UBR").unwrap_or(0);
    // `ProductName` still says "Windows 10" on Windows 11.
    let name = if build >= 22000 { "Windows 11" } else { "Windows 10" };
    let display = reg_string(KEY, "DisplayVersion").map(|d| format!(" {d}")).unwrap_or_default();
    format!("{name}{display} (build {build}.{ubr})")
}

#[cfg(target_os = "linux")]
fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_owned())
        })
        .unwrap_or_else(|| "Linux".into())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn os_name() -> String {
    std::env::consts::OS.into()
}

#[cfg(windows)]
fn cpu_name() -> Option<String> {
    reg_string(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
}

#[cfg(target_os = "linux")]
fn cpu_name() -> Option<String> {
    let t = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    t.lines().find_map(|l| l.strip_prefix("model name").and_then(|r| r.split_once(':')).map(|(_, v)| v.trim().to_owned()))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn cpu_name() -> Option<String> {
    None
}

#[cfg(windows)]
fn ram_bytes() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: zeroed plain-data struct with its size set, as the API asks.
    let mut m: MEMORYSTATUSEX = unsafe { core::mem::zeroed() };
    m.dwLength = core::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `m` is a valid, sized MEMORYSTATUSEX.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some((m.ullTotalPhys, m.ullAvailPhys))
}

#[cfg(target_os = "linux")]
fn ram_bytes() -> Option<(u64, u64)> {
    let t = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb = |key: &str| -> Option<u64> {
        t.lines().find_map(|l| l.strip_prefix(key)).and_then(|r| r.split_whitespace().next()).and_then(|n| n.parse::<u64>().ok())
    };
    Some((kb("MemTotal:")? * 1024, kb("MemAvailable:").unwrap_or(0) * 1024))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn ram_bytes() -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn lines_are_filled() {
        assert!(super::os_line().contains(std::env::consts::ARCH));
        assert!(super::cpu_line().contains("threads"));
        assert!(super::ram_line().contains("GB"));
    }
}

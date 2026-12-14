// SPDX-License-Identifier: GPL-3.0-or-later
//! Blocking HTTP(S) client on WinHTTP (system proxy settings and certificate store), shared by
//! the mod's server browser and the dedicated server's list heartbeat and account checks
//! (0.5.0: the Cloudflare list service is https-only). Not for the game thread. Off Windows the
//! same [`request`] runs the system `curl` instead.

/// One request. `headers` are `(name, value)` pairs.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub secure: bool,
    pub host: &'a str,
    pub port: u16,
    pub method: &'a str,
    pub path: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: Option<&'a [u8]>,
    pub user_agent: &'a str,
    pub timeout_ms: i32,
    pub max_body: usize,
}

pub fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

#[cfg(windows)]
fn wide_nul(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn format_winhttp_error(code: u32) -> String {
    match code {
        12002 => "timed out".to_owned(),
        12007 => "could not resolve host".to_owned(),
        12029 => "cannot connect".to_owned(),
        12030 => "connection reset".to_owned(),
        12031 => "connection closed".to_owned(),
        12152 => "invalid server response".to_owned(),
        12175 => "TLS handshake failed".to_owned(),
        12037 | 12038 | 12044 | 12045 | 12057 => "TLS certificate error".to_owned(),
        other => format!("network error ({other})"),
    }
}

#[cfg(windows)]
struct WinHttpHandle(*mut std::ffi::c_void);

#[cfg(windows)]
impl WinHttpHandle {
    fn new(raw: *mut std::ffi::c_void) -> Option<Self> {
        if raw.is_null() { None } else { Some(Self(raw)) }
    }

    fn raw(&self) -> *mut std::ffi::c_void {
        self.0
    }
}

#[cfg(windows)]
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
pub fn request(req: &Request<'_>) -> Result<(u32, Vec<u8>), String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpSetTimeouts,
    };

    let ua_w = wide_nul(req.user_agent);
    let host_w = wide_nul(req.host);
    let method_w = wide_nul(req.method);
    let path_w = wide_nul(req.path);

    let access_type = if is_loopback_host(req.host) {
        WINHTTP_ACCESS_TYPE_NO_PROXY
    } else {
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    };

    let headers_joined = if req.headers.is_empty() {
        String::new()
    } else {
        let mut s = String::new();
        for (i, (k, v)) in req.headers.iter().enumerate() {
            if i > 0 {
                s.push_str("\r\n");
            }
            s.push_str(k);
            s.push_str(": ");
            s.push_str(v);
        }
        s
    };
    let headers_w = if headers_joined.is_empty() {
        Vec::new()
    } else {
        wide_nul(&headers_joined)
    };

    unsafe {
        let h_session = WinHttpHandle::new(WinHttpOpen(
            ua_w.as_ptr(),
            access_type,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ))
        .ok_or_else(|| format_winhttp_error(GetLastError()))?;

        let _ = WinHttpSetTimeouts(
            h_session.raw(),
            req.timeout_ms,
            req.timeout_ms,
            req.timeout_ms,
            req.timeout_ms,
        );

        let h_connect =
            WinHttpHandle::new(WinHttpConnect(h_session.raw(), host_w.as_ptr(), req.port, 0))
                .ok_or_else(|| format_winhttp_error(GetLastError()))?;

        let flags = if req.secure { WINHTTP_FLAG_SECURE } else { 0 };
        let h_req = WinHttpHandle::new(WinHttpOpenRequest(
            h_connect.raw(),
            method_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        ))
        .ok_or_else(|| format_winhttp_error(GetLastError()))?;

        let resp_timeout = req.timeout_ms as u32;
        let _ = WinHttpSetOption(
            h_req.raw(),
            WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
            (&raw const resp_timeout).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );

        let (hdr_ptr, hdr_len) = if headers_w.is_empty() {
            (std::ptr::null(), 0u32)
        } else {
            (headers_w.as_ptr(), (headers_w.len() - 1) as u32)
        };
        let (body_ptr, body_len) = match req.body {
            Some(b) if !b.is_empty() => (b.as_ptr().cast::<c_void>(), b.len() as u32),
            _ => (std::ptr::null(), 0u32),
        };

        if WinHttpSendRequest(
            h_req.raw(),
            hdr_ptr,
            hdr_len,
            body_ptr,
            body_len,
            body_len,
            0,
        ) == 0
        {
            return Err(format_winhttp_error(GetLastError()));
        }

        if WinHttpReceiveResponse(h_req.raw(), std::ptr::null_mut()) == 0 {
            return Err(format_winhttp_error(GetLastError()));
        }

        let mut status_code: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            h_req.raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&raw mut status_code).cast::<c_void>(),
            &raw mut status_len,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(format_winhttp_error(GetLastError()));
        }

        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let remaining_plus_one = (req.max_body + 1).saturating_sub(out.len());
            if remaining_plus_one == 0 {
                return Err(format!("response exceeded {} KiB limit", req.max_body / 1024));
            }
            let to_read = chunk.len().min(remaining_plus_one) as u32;
            let mut bytes_read: u32 = 0;
            if WinHttpReadData(
                h_req.raw(),
                chunk.as_mut_ptr().cast::<c_void>(),
                to_read,
                &raw mut bytes_read,
            ) == 0
            {
                return Err(format_winhttp_error(GetLastError()));
            }
            if bytes_read == 0 {
                break;
            }
            let n = bytes_read as usize;
            if out.len() + n > req.max_body {
                return Err(format!("response exceeded {} KiB limit", req.max_body / 1024));
            }
            out.extend_from_slice(&chunk[..n]);
        }

        Ok((status_code, out))
    }
}

/// Arguments for the system `curl` (off Windows). Nothing secret is here: headers and body go
/// through stdin ([`curl_stdin`]), so they never show in the process list.
pub fn curl_args(req: &Request<'_>) -> Vec<String> {
    let secs = (req.timeout_ms.max(1000) as u32).div_ceil(1000).to_string();
    let host = if req.host.contains(':') { format!("[{}]", req.host) } else { req.host.to_owned() };
    let url = format!("{}://{host}:{}{}", if req.secure { "https" } else { "http" }, req.port, req.path);
    [
        "-sS", "--max-time", &secs, "--connect-timeout", &secs, "-X", req.method, "-A", req.user_agent,
        "-K", "-", "-o", "-", "-w", "\n%{http_code}", "--url", &url,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// A quoted value in a curl config file.
fn curl_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The curl config fed on stdin (`-K -`): headers and the body.
pub fn curl_stdin(req: &Request<'_>) -> Result<String, String> {
    let mut cfg = String::new();
    for (k, v) in req.headers {
        if format!("{k}{v}").contains(['\r', '\n']) {
            return Err("header contains a line break".to_owned());
        }
        cfg.push_str(&format!("header = {}\n", curl_quote(&format!("{k}: {v}"))));
    }
    if let Some(b) = req.body {
        let text = std::str::from_utf8(b).map_err(|_| "request body is not UTF-8".to_owned())?;
        // data-raw never reads a file, even if the body starts with '@'.
        cfg.push_str(&format!("data-raw = {}\n", curl_quote(text)));
    }
    Ok(cfg)
}

/// curl config line sending a file as the body unchanged (0.20.0: icon uploads off Windows; a
/// binary body cannot go through `data-raw`).
pub fn curl_binary_body(path: &std::path::Path) -> String {
    format!("data-binary = {}\n", curl_quote(&format!("@{}", path.display())))
}

/// Splits curl's stdout (`body` + `\n` + status code, from `-w`) into `(status, body)`.
pub fn parse_curl_output(out: &[u8]) -> Result<(u32, Vec<u8>), String> {
    let at = out.iter().rposition(|&b| b == b'\n').ok_or("curl sent no status")?;
    let status = std::str::from_utf8(&out[at + 1..])
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|s| *s > 0)
        .ok_or("no HTTP response")?;
    Ok((status, out[..at].to_vec()))
}

/// Off Windows: runs the system `curl` (no TLS library is linked into the server).
#[cfg(not(windows))]
pub fn request(req: &Request<'_>) -> Result<(u32, Vec<u8>), String> {
    // A non-UTF-8 body (an icon) goes through a temporary file; it is public data.
    let mut temp = None;
    let stdin = match req.body.filter(|b| std::str::from_utf8(b).is_err()) {
        Some(bin) => {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir().join(format!("vicelink-upload-{}-{nanos}.bin", std::process::id()));
            std::fs::write(&path, bin).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            let mut cfg = curl_stdin(&Request { body: None, ..*req })?;
            cfg.push_str(&curl_binary_body(&path));
            temp = Some(path);
            cfg
        }
        None => curl_stdin(req)?,
    };
    let result = run_curl(req, &stdin);
    if let Some(p) = temp {
        let _ = std::fs::remove_file(p);
    }
    result
}

#[cfg(not(windows))]
fn run_curl(req: &Request<'_>, stdin: &str) -> Result<(u32, Vec<u8>), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("curl")
        .args(curl_args(req))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "the curl program is missing: install it (e.g. apt install curl) to reach https:// list services".to_owned()
            }
            _ => format!("cannot run curl: {e}"),
        })?;
    if let Some(mut pipe) = child.stdin.take() {
        pipe.write_all(stdin.as_bytes()).map_err(|e| format!("cannot talk to curl: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("curl failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().next().unwrap_or("").trim().trim_start_matches("curl: ");
        return Err(if line.is_empty() { format!("curl failed ({})", out.status) } else { line.to_owned() });
    }
    if out.stdout.len() > req.max_body + 8 {
        return Err(format!("response exceeded {} KiB limit", req.max_body / 1024));
    }
    parse_curl_output(&out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req<'a>(headers: &'a [(&'a str, &'a str)], body: Option<&'a [u8]>) -> Request<'a> {
        Request {
            secure: true,
            host: "list.example.workers.dev",
            port: 443,
            method: "DELETE",
            path: "/v1/heartbeat/ab",
            headers,
            body,
            user_agent: "vicelink-mp-server/1.0",
            timeout_ms: 5000,
            max_body: 16 * 1024,
        }
    }

    #[test]
    fn curl_args_hold_no_secret() {
        let headers = [("X-Server-Secret", "s3cr3t")];
        let r = req(&headers, Some(br#"{"secret":"s3cr3t","name":"a\"b"}"#));
        let args = curl_args(&r);
        assert!(args.iter().all(|a| !a.contains("s3cr3t")), "{args:?}");
        assert_eq!(args.last().unwrap(), "https://list.example.workers.dev:443/v1/heartbeat/ab");
        assert!(args.windows(2).any(|w| w == ["--max-time", "5"]));
        assert!(args.windows(2).any(|w| w == ["-K", "-"]));
        assert!(args.windows(2).any(|w| w == ["-X", "DELETE"]));
        let stdin = curl_stdin(&r).unwrap();
        assert_eq!(
            stdin,
            "header = \"X-Server-Secret: s3cr3t\"\ndata-raw = \"{\\\"secret\\\":\\\"s3cr3t\\\",\\\"name\\\":\\\"a\\\\\\\"b\\\"}\"\n"
        );
        assert!(curl_stdin(&req(&[("X", "a\r\nY: b")], None)).is_err());
        assert_eq!(
            curl_binary_body(std::path::Path::new("/tmp/vicelink-upload-1.bin")),
            "data-binary = \"@/tmp/vicelink-upload-1.bin\"\n"
        );
        let v6 = Request { host: "::1", secure: false, port: 8080, ..req(&[], None) };
        assert_eq!(curl_args(&v6).last().unwrap(), "http://[::1]:8080/v1/heartbeat/ab");
    }

    #[test]
    fn curl_output_parsing() {
        assert_eq!(parse_curl_output(b"{\"ok\":1}\n201").unwrap(), (201, b"{\"ok\":1}".to_vec()));
        assert_eq!(parse_curl_output(b"\n204").unwrap(), (204, Vec::new()));
        assert_eq!(parse_curl_output(b"line1\nline2\n200").unwrap().1, b"line1\nline2".to_vec());
        assert!(parse_curl_output(b"\n000").is_err());
        assert!(parse_curl_output(b"").is_err());
    }
}

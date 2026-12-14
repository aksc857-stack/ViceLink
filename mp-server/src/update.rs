// SPDX-License-Identifier: GPL-3.0-or-later
//! `vicelink-server update`: replaces this program with the newest signed release, safely.
//!
//! 1. Runs this program's own `--check-config` first: a server.ini the new version would refuse
//!    (a weak password) stops the update before anything is downloaded.
//! 2. Finds the newest release on the release page (Forgejo API, https).
//! 3. Downloads `SHA256SUMS.txt` and its signature and checks the signature with the release key
//!    built into this program, then downloads this system's server program and checks its
//!    SHA-256 against the signed list. Anything that does not match is thrown away.
//! 4. Copies server.ini, every data file and this program to `backups/update-<time>/`.
//! 5. Puts the new program in place and runs it with `--check-config`; if that fails the old
//!    program is put back. Data files are only read, never changed or deleted.
//! 6. If a server is running on this machine's port, it gets `update-notice` through
//!    console.cmd: players see a countdown, the server stops cleanly, and the service
//!    (systemd, or the Windows task's loop) starts it again on the new program.
//!
//! Not for Docker: there `deploy.sh <tag>` builds and swaps the image.

use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use vicelink_mp_server::config::{self, Config};
use vicelink_mp_server::logging::{unix_now, utc_parts};
use vicelink_mp_server::release::{
    RELEASE_PUBLIC_KEY, SIG_NAME, SUMS_NAME, hex, listed_sum, newest_tag, parse_version, release_tags, server_asset_name, sha256,
    verify_sums,
};

const RELEASES_BASE: &str = "https://git.gtahub.st";
const REPO: &str = "NextMP/ViceLink";
/// Releases asked for (newest first): plenty to find the newest stable one.
const RELEASES_LIMIT: u32 = 50;
/// The server program is a few MB; anything bigger is refused.
const MAX_BINARY_BYTES: usize = 128 * 1024 * 1024;
const MAX_SMALL_BYTES: usize = 8 * 1024 * 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_NOTICE_SECS: u32 = 60;

pub const USAGE: &str = "\
vicelink-server update [OPTIONS]: install the newest signed server release (not for Docker)

  --dry-run             download and check everything, change nothing
  --pre                 also take pre-releases (tags like v0.20.0-pre)
  --tag <vX.Y.Z>        install exactly this release (also older ones: a manual rollback)
  --config, -c <FILE>   the server's INI (default: vicelink-mp-server.ini next to the program);
                        its folder holds the data files and gets backups/update-<time>/
  --notice-secs <N>     countdown for players of a running server, then it restarts (default 60;
                        0 = do not tell it, restart it yourself)

Needs write access to the program's folder (Linux: sudo). Environment VICELINK_UPDATE_URL
replaces https://git.gtahub.st (a mirror or a test server); signatures are still required.";

struct Options {
    dry_run: bool,
    pre: bool,
    tag: Option<String>,
    ini: PathBuf,
    explicit_ini: bool,
    notice_secs: u32,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut o = Options { dry_run: false, pre: false, tag: None, ini: config::default_ini_path(), explicit_ini: false, notice_secs: DEFAULT_NOTICE_SECS };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |what: &str| it.next().cloned().ok_or_else(|| format!("{a} needs {what}"));
        match a.as_str() {
            "--dry-run" => o.dry_run = true,
            "--pre" => o.pre = true,
            "--tag" => o.tag = Some(val("a release tag")?),
            "--config" | "-c" => {
                o.ini = PathBuf::from(val("a file path")?);
                o.explicit_ini = true;
            }
            "--notice-secs" => o.notice_secs = val("seconds")?.parse().map_err(|_| "--notice-secs needs a number")?,
            other => return Err(format!("unknown option: {other}")),
        }
    }
    Ok(o)
}

/// Runs the subcommand; the process exit code.
pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return 0;
    }
    let opts = match parse_options(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return 2;
        }
    };
    match update(&opts) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("[update] FAILED: {e}");
            eprintln!("[update] Nothing was changed unless a line above says so.");
            1
        }
    }
}

fn say(msg: impl AsRef<str>) {
    println!("[update] {}", msg.as_ref());
}

fn update(o: &Options) -> Result<(), String> {
    if cfg!(target_os = "linux") && Path::new("/.dockerenv").exists() {
        return Err("this is a Docker container: update with deploy.sh <tag> on the host instead".into());
    }
    if o.explicit_ini && !o.ini.is_file() {
        return Err(format!("{} does not exist", o.ini.display()));
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program's path: {e}"))?;
    let data_dir = o.ini.parent().filter(|p| !p.as_os_str().is_empty()).map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let current = env!("CARGO_PKG_VERSION");
    say(format!("This program: {} (version {current})", exe.display()));
    say(format!("Settings: {} (data folder {})", o.ini.display(), data_dir.display()));

    // 1. The settings must pass today's checks before anything changes.
    self_check(&exe, &o.ini, o.ini.is_file()).map_err(|e| format!("{e}\nFix server.ini first (a strong password: vicelink-server gen-password), then update again."))?;

    // 2. Which release.
    let base = std::env::var("VICELINK_UPDATE_URL").ok().map(|u| u.trim().trim_end_matches('/').to_owned()).filter(|u| !u.is_empty());
    let base = base.as_deref().unwrap_or(RELEASES_BASE);
    let tag = match &o.tag {
        Some(t) => {
            parse_version(t).ok_or_else(|| format!("{t} is not a release tag like v0.20.0"))?;
            t.clone()
        }
        None => {
            say("Looking for the newest release");
            let json = fetch(&format!("{base}/api/v1/repos/{REPO}/releases?limit={RELEASES_LIMIT}"), MAX_SMALL_BYTES)?;
            let tags = release_tags(&String::from_utf8_lossy(&json));
            let newest = newest_tag(&tags, o.pre).ok_or("no release found on the release page")?.clone();
            let have = parse_version(current).ok_or("this program's version is unreadable")?;
            if parse_version(&newest).is_none_or(|v| v <= have) {
                say(format!("Already up to date: {current} (newest release {newest}). Nothing to do."));
                return Ok(());
            }
            newest
        }
    };
    let (maj, min, pat, _) = parse_version(&tag).ok_or("bad tag")?;
    let version = format!("{maj}.{min}.{pat}");
    say(format!("Release {tag}"));

    // 3. Download and check.
    let url = |name: &str| format!("{base}/{REPO}/releases/download/{tag}/{name}");
    let sums = fetch(&url(SUMS_NAME), MAX_SMALL_BYTES)?;
    let sig = fetch(&url(SIG_NAME), MAX_SMALL_BYTES).map_err(|e| format!("{tag} has no {SIG_NAME} ({e}): unsigned releases are never installed"))?;
    verify_sums(&sums, &String::from_utf8_lossy(&sig), &RELEASE_PUBLIC_KEY)?;
    say(format!("{SUMS_NAME}: signature OK (Vice Link release key)"));
    let asset = server_asset_name();
    let want = listed_sum(&String::from_utf8_lossy(&sums), &asset)
        .ok_or_else(|| format!("{tag} has no server program for this system ({asset})"))?;
    say(format!("Downloading {asset}"));
    let bin = fetch(&url(&asset), MAX_BINARY_BYTES)?;
    let got = sha256(&bin);
    if got != want {
        return Err(format!("{asset}: SHA-256 {} does not match the signed list ({}); download thrown away", hex(&got), hex(&want)));
    }
    say(format!("{asset}: {} bytes, SHA-256 OK", bin.len()));

    let running = server_running(&o.ini);
    let backup_dir = data_dir.join("backups").join(format!("update-{}", stamp()));
    if o.dry_run {
        say(format!("Dry run: would back up the data files and {} to {}", exe.display(), backup_dir.display()));
        say(format!("Dry run: would replace {} with {tag}, run --check-config, and put the old one back if it fails", exe.display()));
        if running && o.notice_secs > 0 {
            say(format!("Dry run: a server is running here: it would get a {} s countdown, then restart", o.notice_secs));
        }
        say("Dry run: nothing was changed");
        return Ok(());
    }

    // 4. Backup.
    let n = backup_for_update(&data_dir, &exe, &backup_dir).map_err(|e| format!("backup to {} failed: {e}", backup_dir.display()))?;
    say(format!("Backed up {n} files to {}", backup_dir.display()));

    // 5. Swap, check, roll back on failure.
    let check_out = swap_in(&exe, &bin, |p| self_check(p, &o.ini, o.ini.is_file()))?;
    if !check_out.contains(&version) {
        say(format!("note: the new program did not report version {version}: {}", check_out.trim()));
    }
    say(format!("Installed {tag}: {}", exe.display()));

    // 6. Restart.
    if running && o.notice_secs > 0 {
        match notify_running_server(&data_dir, o.notice_secs, &tag) {
            Ok(()) => say(format!(
                "The running server got a {} s countdown; then it stops cleanly and the service starts it on {tag}. \
                 Started by hand? Start it again after the countdown.",
                o.notice_secs
            )),
            Err(e) => say(format!("Could not tell the running server ({e}): restart it yourself to use {tag}")),
        }
    } else if running {
        say(format!("A server is running here on the old program: restart it to use {tag}"));
    } else {
        say("No server is running here: start it as usual");
    }
    say(format!("Old program and data are in {} (copy them back to roll back)", backup_dir.display()));
    Ok(())
}

fn stamp() -> String {
    let (y, mo, d, h, mi, s) = utc_parts(unix_now());
    format!("{y:04}-{mo:02}-{d:02}_{h:02}{mi:02}{s:02}")
}

/// Downloads `url` (redirects followed, https only unless the base is a plain-http test URL).
#[cfg(windows)]
fn fetch(url: &str, max: usize) -> Result<Vec<u8>, String> {
    let (secure, rest) = match url.split_once("://") {
        Some(("https", r)) => (true, r),
        Some(("http", r)) => (false, r),
        _ => return Err(format!("not an http(s) URL: {url}")),
    };
    let (hostport, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| format!("bad port in {url}"))?),
        None => (hostport, if secure { 443 } else { 80 }),
    };
    let ua = format!("vicelink-server/{}", env!("CARGO_PKG_VERSION"));
    let (status, body) = vicelink_mp_server::winhttp::request(&vicelink_mp_server::winhttp::Request {
        secure,
        host,
        port,
        method: "GET",
        path,
        headers: &[],
        body: None,
        user_agent: &ua,
        timeout_ms: 120_000,
        max_body: max,
    })
    .map_err(|e| format!("{url}: {e}"))?;
    if status != 200 {
        return Err(format!("{url}: HTTP {status}"));
    }
    Ok(body)
}

/// Downloads `url` with the system curl (redirects followed, https only unless the base is a
/// plain-http test URL).
#[cfg(not(windows))]
fn fetch(url: &str, max: usize) -> Result<Vec<u8>, String> {
    let proto = if url.starts_with("http://") { "=http,https" } else { "=https" };
    let out = Command::new("curl")
        .args(["-fsSL", "--proto", proto, "--proto-redir", proto, "--max-time", "600", "--connect-timeout", "20"])
        .args(["--max-filesize", &max.to_string(), "-A", concat!("vicelink-server/", env!("CARGO_PKG_VERSION")), "--url", url])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => "the curl program is missing: install it (apt install curl ca-certificates)".to_owned(),
            _ => format!("cannot run curl: {e}"),
        })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{url}: {}", err.lines().next().unwrap_or("download failed").trim_start_matches("curl: ")));
    }
    if out.stdout.len() > max {
        return Err(format!("{url}: bigger than {max} bytes"));
    }
    Ok(out.stdout)
}

/// Runs `exe --check-config [--config ini]`; its output on success.
fn self_check(exe: &Path, ini: &Path, ini_exists: bool) -> Result<String, String> {
    let mut cmd = Command::new(exe);
    cmd.arg("--check-config");
    if ini_exists {
        cmd.arg("--config").arg(ini);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    let deadline = Instant::now() + CHECK_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} --check-config did not finish in {} s", exe.display(), CHECK_TIMEOUT.as_secs()));
            }
            Err(e) => return Err(format!("cannot wait for {}: {e}", exe.display())),
        }
    };
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if status.success() {
        Ok(text)
    } else {
        Err(format!("{} --check-config failed ({status}):\n{}", exe.display(), text.trim()))
    }
}

/// `true` when something holds the server's UDP port here (a running server).
fn server_running(ini: &Path) -> bool {
    let mut cfg = Config::default();
    if let Ok(text) = std::fs::read_to_string(ini) {
        let _ = cfg.apply_ini(&text);
    }
    cfg.port != 0 && matches!(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, cfg.port)), Err(e) if e.kind() == ErrorKind::AddrInUse)
}

/// Asks a running server for a clean restart: `update-notice` added to console.cmd.
fn notify_running_server(data_dir: &Path, secs: u32, tag: &str) -> io::Result<()> {
    use std::io::Write;
    let line = format!("update-notice {secs} Server update to {tag}\n");
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(data_dir.join("console.cmd"))?;
    f.write_all(line.as_bytes())
}

/// Files that are programs or leftovers, not data.
fn skip_in_backup(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [".exe", ".dll", ".pdb", ".new", ".old", ".failed", ".tmp"].iter().any(|s| n.ends_with(s)) || n == "console.cmd" || n == "tunnel-url.txt"
}

/// Copies every data file in `data_dir` (the INI's folder; subfolders too, except logs/ and
/// backups/) and the program `exe` into `dest`. Returns how many files were copied.
fn backup_for_update(data_dir: &Path, exe: &Path, dest: &Path) -> io::Result<usize> {
    std::fs::create_dir_all(dest)?;
    let mut n = 0;
    fn copy_tree(from: &Path, to: &Path, top: bool, exe: &Path, n: &mut usize) -> io::Result<()> {
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if !(top && (name == "logs" || name == "backups")) {
                    std::fs::create_dir_all(to.join(&name))?;
                    copy_tree(&path, &to.join(&name), false, exe, n)?;
                }
            } else if kind.is_file() && !skip_in_backup(&name) && path != exe {
                std::fs::copy(&path, to.join(&name))?;
                *n += 1;
            }
        }
        Ok(())
    }
    copy_tree(data_dir, dest, true, exe, &mut n)?;
    if let Some(name) = exe.file_name() {
        std::fs::copy(exe, dest.join(name))?;
        n += 1;
    }
    give_to_data_owner(data_dir, dest);
    Ok(n)
}

/// Run with sudo, new folders belong to root; the server (another user) must still be able to
/// make its own backups there, so they go to the data folder's owner.
#[cfg(unix)]
fn give_to_data_owner(data_dir: &Path, dest: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::metadata(data_dir) else { return };
    let (uid, gid) = (meta.uid(), meta.gid());
    fn walk(p: &Path, uid: u32, gid: u32) {
        let _ = std::os::unix::fs::lchown(p, Some(uid), Some(gid));
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    walk(&e.path(), uid, gid);
                } else {
                    let _ = std::os::unix::fs::lchown(e.path(), Some(uid), Some(gid));
                }
            }
        }
    }
    if let Some(backups) = dest.parent() {
        let _ = std::os::unix::fs::lchown(backups, Some(uid), Some(gid));
    }
    walk(dest, uid, gid);
}

#[cfg(not(unix))]
fn give_to_data_owner(_data_dir: &Path, _dest: &Path) {}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Puts `new_bytes` in place of `exe`, then runs `check` on it. If the check fails the old
/// program comes back (the failed one is kept as `<exe>.failed`). The old one is kept as
/// `<exe>.old` until it can be deleted (Windows cannot delete a running program).
fn swap_in(exe: &Path, new_bytes: &[u8], check: impl Fn(&Path) -> Result<String, String>) -> Result<String, String> {
    let new = with_suffix(exe, ".new");
    let old = with_suffix(exe, ".old");
    let failed = with_suffix(exe, ".failed");
    let denied = |e: io::Error, what: &str| {
        if e.kind() == ErrorKind::PermissionDenied {
            format!("{what}: permission denied (run the update with sudo, or as the owner of {})", exe.parent().unwrap_or(exe).display())
        } else {
            format!("{what}: {e}")
        }
    };
    write_program(&new, new_bytes).map_err(|e| denied(e, &format!("cannot write {}", new.display())))?;
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(denied(e, &format!("cannot move {} aside", exe.display())));
    }
    if let Err(e) = std::fs::rename(&new, exe) {
        let back = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&new);
        return Err(format!(
            "cannot put the new program in place: {e}; {}",
            if back.is_ok() { "the old one is back".to_owned() } else { format!("RESTORE BY HAND: rename {} to {}", old.display(), exe.display()) }
        ));
    }
    match check(exe) {
        Ok(out) => {
            let _ = std::fs::remove_file(&old);
            say("The new program passed its self-check");
            Ok(out)
        }
        Err(why) => {
            let _ = std::fs::remove_file(&failed);
            let restored = std::fs::rename(exe, &failed).and_then(|()| std::fs::rename(&old, exe));
            match restored {
                Ok(()) => Err(format!("the new program failed its self-check, so the old one is back (the new one is kept as {}):\n{why}", failed.display())),
                Err(e) => Err(format!("the new program failed its self-check AND the old one could not be put back ({e}): RESTORE BY HAND from {}\n{why}", old.display())),
            }
        }
    }
}

fn write_program(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o755);
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("g2mp_update_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn options() {
        let a = |v: &[&str]| parse_options(&v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        let o = a(&["--dry-run", "--pre", "--tag", "v0.20.0", "-c", "x/server.ini", "--notice-secs", "0"]).unwrap();
        assert!(o.dry_run && o.pre && o.explicit_ini);
        assert_eq!((o.tag.as_deref(), o.notice_secs, o.ini), (Some("v0.20.0"), 0, PathBuf::from("x/server.ini")));
        assert_eq!(a(&[]).unwrap().notice_secs, DEFAULT_NOTICE_SECS);
        assert!(a(&["--tag"]).is_err());
        assert!(a(&["--now"]).is_err());
    }

    #[test]
    fn backup_takes_data_and_program_but_not_logs_or_old_backups() {
        let d = temp_dir("backup");
        for f in ["server.ini", "bans.txt", "economy.txt", "players.txt", "server.id", "staff.txt", "audit.txt", "reports.txt", "console.cmd", "cloudflared.exe"] {
            std::fs::write(d.join(f), f).unwrap();
        }
        std::fs::create_dir_all(d.join("logs")).unwrap();
        std::fs::write(d.join("logs").join("a.log"), "x").unwrap();
        std::fs::create_dir_all(d.join("scripts")).unwrap();
        std::fs::write(d.join("scripts").join("welcome.kv"), "x").unwrap();
        std::fs::create_dir_all(d.join("backups").join("2026-12-01_0000")).unwrap();
        let exe = d.join("bin-vicelink-server");
        std::fs::write(&exe, "old program").unwrap();
        let dest = d.join("backups").join("update-x");
        let n = backup_for_update(&d, &exe, &dest).unwrap();
        for f in ["server.ini", "bans.txt", "economy.txt", "players.txt", "server.id", "staff.txt", "audit.txt", "reports.txt", "bin-vicelink-server"] {
            assert!(dest.join(f).is_file(), "{f}");
        }
        assert!(dest.join("scripts").join("welcome.kv").is_file(), "owner scripts' stores");
        for f in ["console.cmd", "cloudflared.exe", "logs", "backups"] {
            assert!(!dest.join(f).exists(), "{f}");
        }
        assert_eq!(n, 10);
        assert!(d.join("server.ini").is_file() && d.join("economy.txt").is_file(), "originals untouched");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn swap_keeps_the_new_program_when_the_check_passes() {
        let d = temp_dir("swap_ok");
        let exe = d.join("vicelink-server");
        std::fs::write(&exe, "old").unwrap();
        let out = swap_in(&exe, b"new", |p| {
            assert_eq!(std::fs::read(p).unwrap(), b"new");
            Ok("Config OK 9.9.9".into())
        })
        .unwrap();
        assert_eq!(out, "Config OK 9.9.9");
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert!(!with_suffix(&exe, ".new").exists() && !with_suffix(&exe, ".old").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn swap_rolls_back_when_the_check_fails() {
        let d = temp_dir("swap_fail");
        let exe = d.join("vicelink-server");
        std::fs::write(&exe, "old").unwrap();
        let err = swap_in(&exe, b"broken", |_| Err("crashed".into())).unwrap_err();
        assert!(err.contains("the old one is back") && err.contains("crashed"), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_eq!(std::fs::read(with_suffix(&exe, ".failed")).unwrap(), b"broken");
        assert!(!with_suffix(&exe, ".old").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_running_server_is_seen_by_its_port() {
        let d = temp_dir("running");
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = sock.local_addr().unwrap().port();
        std::fs::write(d.join("server.ini"), format!("port = {port}\n")).unwrap();
        assert!(server_running(&d.join("server.ini")));
        drop(sock);
        assert!(!server_running(&d.join("server.ini")));
        notify_running_server(&d, 60, "v9.9.9").unwrap();
        notify_running_server(&d, 30, "v9.9.9").unwrap();
        assert_eq!(std::fs::read_to_string(d.join("console.cmd")).unwrap(), "update-notice 60 Server update to v9.9.9\nupdate-notice 30 Server update to v9.9.9\n");
        let _ = std::fs::remove_dir_all(&d);
    }
}

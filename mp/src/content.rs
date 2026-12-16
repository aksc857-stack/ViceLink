// SPDX-License-Identifier: GPL-3.0-or-later
//! A server's files for its resources (0.24.0, the plan's C4.3–C5, `caps::CONTENT`).
//!
//! A resource names its files by SHA-256 ([`vicelink_luau::client::ClientAction::Fetch`]). Before
//! anything is fetched the player agrees once per server ([`crate::gate`]'s "Server Content"
//! page), and again when a server asks for more than before. Then every file comes from the cache
//! (`<data>\cache\objects\<aa>\<sha256>`, shared by all servers) or from the server, chunk by chunk
//! on the reliable channel; each file's hash is checked when it arrives and again when it is
//! read. The work is split by thread: the network thread puts chunks together
//! ([`on_chunk`]), the runtime thread reads and writes the cache and sends requests
//! ([`pump`], [`take_wants`]), and the game thread only takes finished resources ([`take_ready`]).
//!
//! Every wait has a bound: no new byte for [`STALL`] gives up on that resource, with the reason.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(not(test))]
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vicelink_luau::client::FetchRequest;
use vicelink_luau::manifest::{MAX_PACKAGE_BYTES, hex, sha256};

/// No byte for this long while fetching: that resource is given up.
pub const STALL: Duration = Duration::from_secs(30);
/// The cache is trimmed (oldest first) to this size when a session starts (the plan: 2 GiB).
pub const CACHE_BYTES: u64 = 2 << 30;
/// Most bytes of files being put together at once.
const MOST_PARTIAL: usize = 2 * MAX_PACKAGE_BYTES;
/// File remembering what the player allowed, per server key.
pub const CONSENT_FILE: &str = "content-consent.txt";

/// What a resource will do, in the words the consent page shows.
pub fn needs_words(req: &FetchRequest) -> BTreeSet<String> {
    let mut out = BTreeSet::from(["run its own scripts".to_owned()]);
    let n = &req.needs;
    for ui in n["ui"].as_array().into_iter().flatten().filter_map(|u| u.as_str()) {
        out.insert(match ui {
            "web" => "show web pages".to_owned(),
            "hud" => "show its own menus and HUD".to_owned(),
            other => format!("use the screen ({other})"),
        });
    }
    if n["audio"].as_bool() == Some(true) {
        out.insert("play sounds".to_owned());
    }
    if n["input"].as_array().is_some_and(|a| a.iter().any(|i| i.as_str() == Some("capture"))) {
        out.insert("take the mouse and keys while its page is open".to_owned());
    }
    match n["natives"].as_str() {
        Some("standard") => {
            out.insert("call game functions (standard: safe ones)".to_owned());
        }
        Some("extended") => {
            out.insert("EXTENDED game access: can change your game the way a trainer can".to_owned());
        }
        _ => {}
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Consent,
    Fetching,
}

struct Job {
    req: FetchRequest,
    step: Step,
    last_progress: Instant,
}

#[derive(Default)]
struct State {
    dir: Option<PathBuf>,
    /// The joined server's key (hex), for remembering consent.
    server: Option<String>,
    jobs: Vec<Job>,
    /// Hashes the cache has (checked this session).
    have: HashSet<[u8; 32]>,
    /// Asked of the server, not here yet.
    asked: HashSet<[u8; 32]>,
    want_out: Vec<[u8; 32]>,
    partial: HashMap<[u8; 32], Vec<u8>>,
    partial_bytes: usize,
    /// Files the server does not have, or that came wrong: why.
    failed: HashMap<[u8; 32], String>,
    /// The player's answer on the consent page: `Some(true)` allowed.
    answer: Option<bool>,
    asking: bool,
    ready: Vec<(String, BTreeMap<String, Vec<u8>>)>,
    refused: Vec<(String, String)>,
    log: Vec<String>,
    /// Bytes fetched from the server this session, and from the cache.
    fetched: u64,
    from_cache: u64,
}

#[cfg(not(test))]
static STATE: Mutex<Option<State>> = Mutex::new(None);

#[cfg(not(test))]
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(g.get_or_insert_with(State::default))
}

// Tests: one state per test thread (other tests end sessions on their own threads).
#[cfg(test)]
thread_local! {
    static STATE: std::cell::RefCell<State> = std::cell::RefCell::new(State::default());
}

#[cfg(test)]
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn object_path(dir: &Path, h: &[u8; 32]) -> PathBuf {
    let name = hex(h);
    dir.join("cache").join("objects").join(&name[..2]).join(name)
}

/// The cache's copy of `h`, if it is there and right (a wrong copy is deleted).
fn read_cached(dir: &Path, h: &[u8; 32]) -> Option<Vec<u8>> {
    let p = object_path(dir, h);
    let bytes = std::fs::read(&p).ok()?;
    if sha256(&bytes) != *h {
        let _ = std::fs::remove_file(&p);
        return None;
    }
    // Recently used files are kept longest when the cache is trimmed.
    if let Ok(f) = std::fs::File::options().write(true).open(&p) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
    Some(bytes)
}

fn write_cached(dir: &Path, h: &[u8; 32], bytes: &[u8]) -> Result<(), String> {
    let p = object_path(dir, h);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = p.with_extension("part");
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}

/// Oldest files go until the cache is at most `most` bytes. Returns (files removed, bytes left).
pub fn trim_cache(dir: &Path, most: u64) -> (usize, u64) {
    let root = dir.join("cache").join("objects");
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    for sub in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(sub.path()).into_iter().flatten().flatten() {
            if let Ok(m) = f.metadata()
                && m.is_file()
            {
                files.push((m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len(), f.path()));
            }
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    let mut removed = 0;
    for (_, len, path) in files {
        if total <= most {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
            removed += 1;
        }
    }
    (removed, total)
}

fn consent_path(s: &State) -> Option<PathBuf> {
    s.dir.as_ref().map(|d| d.join(CONSENT_FILE))
}

/// What the player allowed this server before (one line per server: `<key> <need>|<need>...`).
fn remembered(s: &State) -> BTreeSet<String> {
    let (Some(path), Some(key)) = (consent_path(s), s.server.as_deref()) else { return BTreeSet::new() };
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once(' ')).filter(|(k, _)| *k == key).flat_map(|(_, n)| n.split('|').map(str::to_owned).collect::<Vec<_>>()).collect()
}

fn remember(s: &State, needs: &BTreeSet<String>) {
    let (Some(path), Some(key)) = (consent_path(s), s.server.as_deref()) else { return };
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = text.lines().filter(|l| !l.starts_with(&format!("{key} "))).map(str::to_owned).collect();
    let all: BTreeSet<String> = remembered(s).union(needs).cloned().collect();
    lines.push(format!("{key} {}", all.into_iter().collect::<Vec<_>>().join("|")));
    let _ = std::fs::write(path, lines.join("\n") + "\n");
}

/// The data folder (the cache and the consent file go in it). Set once at start.
pub fn set_dir(dir: &Path) {
    with(|s| s.dir = Some(dir.to_path_buf()));
}

/// The encrypted session is up with the server whose key is `key`: a new session starts.
pub fn on_secure(key: &[u8]) {
    with(|s| {
        let dir = s.dir.take();
        *s = State { dir, server: Some(key.iter().map(|b| format!("{b:02x}")).collect()), ..State::default() };
        if let Some(d) = s.dir.as_deref() {
            let (removed, left) = trim_cache(d, CACHE_BYTES);
            if removed > 0 {
                s.log.push(format!("[content] cache trimmed: {removed} old files removed, {} MiB kept", left >> 20));
            }
        }
    });
}

/// Not connected (called every tick then): nothing more is fetched. The server key stays (the
/// next session sets its own) and so does what the cache was seen to have.
pub fn on_leave() {
    with(|s| {
        if s.jobs.is_empty() && s.asked.is_empty() && s.ready.is_empty() && s.refused.is_empty() && !s.asking {
            return;
        }
        let (dir, have, server) = (s.dir.take(), std::mem::take(&mut s.have), s.server.take());
        *s = State { dir, have, server, ..State::default() };
    });
    #[cfg(not(test))]
    crate::gate::content_done();
}

/// Game thread: a resource named its files.
pub fn add_job(req: FetchRequest, now: Instant) {
    with(|s| s.jobs.push(Job { req, step: Step::Consent, last_progress: now }));
}

/// The consent page's answer.
pub fn answer(allow: bool) {
    with(|s| s.answer = Some(allow));
}

/// Network thread: a chunk from the server.
pub fn on_chunk(hash: [u8; 32], offset: u32, total: u32, data: &[u8]) {
    with(|s| {
        if !s.asked.contains(&hash) {
            return;
        }
        if total == 0 {
            s.asked.remove(&hash);
            s.failed.insert(hash, "the server does not have it any more".into());
            return;
        }
        if total as usize > MAX_PACKAGE_BYTES {
            s.asked.remove(&hash);
            s.failed.insert(hash, format!("{} MiB is over the {} MiB a file may be", total >> 20, MAX_PACKAGE_BYTES >> 20));
            return;
        }
        let have = s.partial.get(&hash).map_or(0, Vec::len);
        if offset as usize != have {
            return;
        }
        if s.partial_bytes + data.len() > MOST_PARTIAL {
            s.asked.remove(&hash);
            s.partial_bytes -= s.partial.remove(&hash).map_or(0, |b| b.len());
            s.failed.insert(hash, "too many files arriving at once".into());
            return;
        }
        s.partial.entry(hash).or_default().extend_from_slice(data);
        s.partial_bytes += data.len();
        s.fetched += data.len() as u64;
        let now = Instant::now();
        for j in s.jobs.iter_mut().filter(|j| j.req.files.values().any(|h| *h == hash)) {
            j.last_progress = now;
        }
        if s.partial[&hash].len() == total as usize {
            let bytes = s.partial.remove(&hash).unwrap_or_default();
            s.partial_bytes -= bytes.len();
            s.asked.remove(&hash);
            if sha256(&bytes) != hash {
                s.failed.insert(hash, "it came different from what the server named (hash differs)".into());
                return;
            }
            match s.dir.as_deref().map(|d| write_cached(d, &hash, &bytes)) {
                Some(Ok(())) => {
                    s.have.insert(hash);
                }
                Some(Err(e)) => {
                    s.failed.insert(hash, format!("the cache could not keep it: {e}"));
                }
                None => {
                    s.failed.insert(hash, "no cache folder".into());
                }
            }
        }
    });
}

/// Runtime thread, often: consent, cache checks, requests, finished resources, give-ups.
pub fn pump(now: Instant) {
    let mut ask_page: Option<Vec<String>> = None;
    let mut page_done = false;
    with(|s| {
        // An answer counts only for what was asked.
        if !s.jobs.iter().any(|j| j.step == Step::Consent) {
            s.answer = None;
        }
        // Consent: what every waiting resource will do, against what this server was allowed before.
        if s.jobs.iter().any(|j| j.step == Step::Consent) {
            let mut needs = BTreeSet::new();
            let mut bytes = 0u64;
            for j in s.jobs.iter().filter(|j| j.step == Step::Consent) {
                needs.extend(needs_words(&j.req));
                bytes += j.req.bytes;
            }
            let known = remembered(s);
            let decided = if needs.is_subset(&known) { Some(true) } else { s.answer.take() };
            match decided {
                Some(true) => {
                    remember(s, &needs);
                    for j in s.jobs.iter_mut().filter(|j| j.step == Step::Consent) {
                        j.step = Step::Fetching;
                        j.last_progress = now;
                    }
                    if s.asking {
                        s.log.push("[content] the player allowed this server's content".into());
                    }
                    s.asking = false;
                    page_done = true;
                }
                Some(false) => {
                    let names: Vec<String> = s.jobs.iter().filter(|j| j.step == Step::Consent).map(|j| j.req.resource.clone()).collect();
                    s.jobs.retain(|j| j.step != Step::Consent);
                    s.refused.extend(names.into_iter().map(|n| (n, "the player said no".to_owned())));
                    s.asking = false;
                    page_done = true;
                }
                None if !s.asking => {
                    s.asking = true;
                    let mut lines = vec![format!(
                        "This server uses {} packages ({}).",
                        s.jobs.iter().filter(|j| j.step == Step::Consent).count(),
                        size_words(bytes)
                    )];
                    lines.push("It will:".to_owned());
                    lines.extend(needs.iter().map(|n| format!("  {n}")));
                    let titles: Vec<String> = s.jobs.iter().filter(|j| j.step == Step::Consent).map(|j| title_line(&j.req)).collect();
                    lines.push("Packages:".to_owned());
                    lines.extend(titles.into_iter().map(|t| format!("  {t}")));
                    ask_page = Some(lines);
                }
                None => {}
            }
        }
        // Fetching: the cache first, then the server.
        let dir = s.dir.clone();
        let mut finished = Vec::new();
        for (i, j) in s.jobs.iter().enumerate().filter(|(_, j)| j.step == Step::Fetching) {
            let mut missing = false;
            for h in j.req.files.values() {
                if s.have.contains(h) || s.asked.contains(h) || s.failed.contains_key(h) {
                    missing |= !s.have.contains(h);
                    continue;
                }
                if let Some(d) = dir.as_deref()
                    && let Some(b) = read_cached(d, h)
                {
                    s.from_cache += b.len() as u64;
                    s.have.insert(*h);
                    continue;
                }
                missing = true;
                s.asked.insert(*h);
                s.want_out.push(*h);
            }
            let failed = j.req.files.iter().find_map(|(p, h)| s.failed.get(h).map(|why| format!("{p}: {why}")));
            if let Some(why) = failed {
                finished.push((i, Err(why)));
            } else if !missing {
                finished.push((i, Ok(())));
            } else if now.saturating_duration_since(j.last_progress) >= STALL {
                finished.push((i, Err(format!("nothing came from the server for {} s", STALL.as_secs()))));
            }
        }
        for (i, result) in finished.into_iter().rev() {
            let j = s.jobs.remove(i);
            match result {
                Ok(()) => {
                    let files: Option<BTreeMap<String, Vec<u8>>> =
                        j.req.files.iter().map(|(p, h)| Some((p.clone(), dir.as_deref().and_then(|d| read_cached(d, h))?))).collect();
                    match files {
                        Some(f) => {
                            s.log.push(format!("[content] {} ready: {} files", j.req.resource, f.len()));
                            s.ready.push((j.req.resource, f));
                        }
                        None => s.refused.push((j.req.resource, "a file left the cache before it could start".into())),
                    }
                }
                Err(why) => s.refused.push((j.req.resource, why)),
            }
        }
    });
    // Tests leave the gate page alone (its state is shared by the whole process).
    #[cfg(not(test))]
    if let Some(lines) = ask_page {
        crate::gate::ask_content(lines);
    } else if page_done {
        crate::gate::content_done();
    }
    #[cfg(test)]
    let _ = (ask_page, page_done);
}

fn size_words(bytes: u64) -> String {
    if bytes >= 1 << 20 { format!("{:.1} MB", bytes as f64 / f64::from(1 << 20)) } else { format!("{} KB", bytes.div_ceil(1024)) }
}

fn title_line(r: &FetchRequest) -> String {
    let mut t = r.title.clone();
    if !r.version.is_empty() {
        t.push_str(&format!(" {}", r.version));
    }
    if let Some(a) = r.authors.first() {
        // An author key (`Name <ed25519:...>`) is shown by name only until signatures are checked.
        t.push_str(&format!(" by {}", a.split(" <").next().unwrap_or(a)));
    }
    t.push_str(&format!(", {}", size_words(r.bytes)));
    t
}

/// Runtime thread: hashes to ask the server for now.
pub fn take_wants() -> Vec<[u8; 32]> {
    with(|s| std::mem::take(&mut s.want_out))
}

/// Game thread: resources whose files are all here (start them), and ones given up (with why).
pub fn take_ready() -> (Vec<(String, BTreeMap<String, Vec<u8>>)>, Vec<(String, String)>) {
    with(|s| (std::mem::take(&mut s.ready), std::mem::take(&mut s.refused)))
}

/// Lines for the log.
pub fn take_log() -> Vec<String> {
    with(|s| std::mem::take(&mut s.log))
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test drives the whole flow: the state is one per process.
    #[test]
    fn consent_then_cache_then_server_then_ready_and_bad_files_refused() {
        let dir = std::env::temp_dir().join(format!("vl-content-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        set_dir(&dir);
        on_secure(&[1, 2, 3]);
        let a = b"print('a')".to_vec();
        let big: Vec<u8> = (0..5_000u32).map(|i| i as u8).collect();
        let (ha, hb) = (sha256(&a), sha256(&big));
        write_cached(&dir, &ha, &a).unwrap();
        let req = FetchRequest {
            resource: "shop".into(),
            title: "Corner Shop".into(),
            version: "1.0".into(),
            authors: vec!["Someone <ed25519:abc>".into()],
            needs: serde_json::json!({ "ui": ["web"], "audio": true }),
            bytes: 5_010,
            files: BTreeMap::from([("c.luau".to_owned(), ha), ("song.ogg".to_owned(), hb)]),
        };
        let t0 = Instant::now();
        add_job(req.clone(), t0);
        pump(t0);
        assert!(take_wants().is_empty(), "nothing fetched before the player agrees");
        assert!(with(|s| s.asking), "the page asks");
        answer(true);
        pump(t0);
        assert_eq!(take_wants(), vec![hb], "the cached file is not fetched");
        assert!(!with(|s| s.asking));
        on_chunk(hb, 0, big.len() as u32, &big[..960]);
        on_chunk(hb, 5, big.len() as u32, &big[..10]); // out of place: ignored
        on_chunk(hb, 960, big.len() as u32, &big[960..]);
        pump(t0);
        let (ready, refused) = take_ready();
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].1["song.ogg"], big);
        // The same server again: no question (remembered), everything from the cache.
        on_secure(&[1, 2, 3]);
        add_job(req.clone(), t0);
        pump(t0);
        assert!(take_wants().is_empty());
        assert_eq!(take_ready().0.len(), 1, "started from the cache alone");
        // A wrong file is refused with the reason; a silent server is given up after STALL.
        on_secure(&[9]);
        let bad = FetchRequest { files: BTreeMap::from([("x.luau".to_owned(), [5; 32])]), ..req.clone() };
        add_job(bad, t0);
        answer(true);
        pump(t0);
        assert_eq!(take_wants(), vec![[5; 32]]);
        on_chunk([5; 32], 0, 3, b"abc");
        pump(t0);
        let (_, refused) = take_ready();
        assert!(refused[0].1.contains("hash differs"), "{refused:?}");
        let quiet = FetchRequest { files: BTreeMap::from([("y.luau".to_owned(), [6; 32])]), ..req };
        add_job(quiet, t0);
        pump(t0);
        assert_eq!(take_wants(), vec![[6; 32]], "allowed before: no question");
        pump(t0 + STALL);
        let (_, refused) = take_ready();
        assert!(refused[0].1.contains("nothing came"), "{refused:?}");
        on_leave();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trimming_keeps_the_newest() {
        let dir = std::env::temp_dir().join(format!("vl-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for i in 0..4u8 {
            write_cached(&dir, &[i; 32], &[i; 1000]).unwrap();
            let f = std::fs::File::options().write(true).open(object_path(&dir, &[i; 32])).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000 + u64::from(i))).unwrap();
        }
        assert_eq!(trim_cache(&dir, 2_500), (2, 2_000));
        assert!(object_path(&dir, &[3; 32]).exists() && !object_path(&dir, &[0; 32]).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Crash marker (0.25.1): a step that calls into the game's own code can take the whole game
//! down, and no Rust code can catch that. So such a step first leaves a marker file with its name
//! and takes it away when it returns. If the game closes in between, the next start finds the
//! marker, turns that step off (kept in [`OFF_FILE`] with the mod's version), logs it and tells the
//! player. A step that is off is skipped: the feature stops working instead of closing the game
//! again. A new mod version turns every step back on, since it may carry the fix.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One marker per step: `crash-marker-<name>.txt`.
const MARKER_PREFIX: &str = "crash-marker-";
const OFF_FILE: &str = "turned-off.txt";

/// What the player reads (translated by the UI's table).
pub const NOTICE: &str = "A Vice Link feature closed the game last time, so it is off now. Type /sendlogs to send logs to fix it";

struct State {
    dir: Option<PathBuf>,
    version: String,
    off: BTreeSet<String>,
}

static STATE: Mutex<State> = Mutex::new(State { dir: None, version: String::new(), off: BTreeSet::new() });

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    f(&mut STATE.lock().unwrap_or_else(|p| p.into_inner()))
}

/// `version name` lines; only this version's count.
fn parse_off(text: &str, version: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| {
            let (v, name) = l.trim().split_once(' ')?;
            (v == version && !name.trim().is_empty()).then(|| name.trim().to_owned())
        })
        .collect()
}

fn format_off(off: &BTreeSet<String>, version: &str) -> String {
    off.iter().map(|n| format!("{version} {n}\n")).collect()
}

fn marker(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{MARKER_PREFIX}{name}.txt"))
}

/// At start: markers left by a closed game turn their steps off. Returns those steps.
pub fn init(dir: &Path, version: &str) -> Vec<String> {
    let mut crashed = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            if let Some(name) = file.strip_prefix(MARKER_PREFIX).and_then(|n| n.strip_suffix(".txt")) {
                crashed.push(name.to_owned());
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let mut off = parse_off(&std::fs::read_to_string(dir.join(OFF_FILE)).unwrap_or_default(), version);
    off.extend(crashed.iter().cloned());
    let path = dir.join(OFF_FILE);
    let _ = if off.is_empty() { std::fs::remove_file(&path) } else { std::fs::write(&path, format_off(&off, version)) };
    let log = crate::diag::log();
    for name in &crashed {
        if let Some(l) = log {
            l.error(format!("[safety] the game closed while '{name}' ran last time: it is turned off until the next Vice Link version (delete {OFF_FILE} to try it again)"));
        }
    }
    if let Some(l) = log {
        if !off.is_empty() {
            l.warn(format!("[safety] turned off after a crash: {}", off.iter().cloned().collect::<Vec<_>>().join(", ")));
        }
    }
    with(|s| {
        s.dir = Some(dir.to_owned());
        s.version = version.to_owned();
        s.off = off;
    });
    crashed
}

/// Whether `name` was turned off after a crash.
pub fn is_off(name: &str) -> bool {
    with(|s| s.off.contains(name))
}

/// Takes the marker away when the step returns, also when it panics (a panic is no crash).
struct Marked(Option<PathBuf>);

impl Drop for Marked {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Runs `f` with its marker in place; `None` (and `f` not run) when `name` is off.
/// `name`: letters, digits and `-` only (it is part of a file name). Not for every frame.
pub fn run<T>(name: &'static str, f: impl FnOnce() -> T) -> Option<T> {
    if is_off(name) {
        return None;
    }
    let path = with(|s| s.dir.as_ref().map(|d| marker(d, name)));
    let marked = Marked(path.filter(|p| std::fs::write(p, name).is_ok()));
    let r = f();
    drop(marked);
    Some(r)
}

/// For a step whose risk outlives one call (a hook: the first calls through it come later):
/// leaves the marker until [`end`]. `false` (no marker) when `name` is off.
pub fn begin(name: &'static str) -> bool {
    if is_off(name) {
        return false;
    }
    if let Some(p) = with(|s| s.dir.as_ref().map(|d| marker(d, name))) {
        let _ = std::fs::write(p, name);
    }
    true
}

/// Takes the marker of [`begin`] away: the step proved itself.
pub fn end(name: &'static str) {
    if let Some(p) = with(|s| s.dir.as_ref().map(|d| marker(d, name))) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_left_marker_turns_its_step_off_until_a_new_version() {
        let dir = std::env::temp_dir().join(format!("vl-crash-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(init(&dir, "1.0").is_empty());
        assert_eq!(run("step-a", || 5), Some(5));
        assert!(!marker(&dir, "step-a").exists(), "the marker goes when the step returns");

        // A panic is no crash: the marker goes too.
        let _ = std::panic::catch_unwind(|| run("step-b", || panic!("boom")));
        assert!(!marker(&dir, "step-b").exists());

        // The game closed inside step-a: its marker is still there at the next start.
        std::fs::write(marker(&dir, "step-a"), "step-a").unwrap();
        assert_eq!(init(&dir, "1.0"), vec!["step-a".to_owned()]);
        assert!(is_off("step-a"));
        assert_eq!(run("step-a", || 5), None, "skipped while off");
        assert!(!is_off("step-b"));

        // begin/end: the marker stays until the step proved itself.
        assert!(begin("step-c"));
        assert!(marker(&dir, "step-c").exists());
        end("step-c");
        assert!(!marker(&dir, "step-c").exists());

        // Still off after a restart, on again with a new version.
        assert!(init(&dir, "1.0").is_empty());
        assert!(is_off("step-a"));
        init(&dir, "1.1");
        assert!(!is_off("step-a"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! The server's money in the game's own wallet (0.25.0), in place of the mod's money card.
//!
//! - On a server the game's wallet and bank show the server's balance (`economy::balance`): the
//!   story amounts are kept first (per character inventory, also in `story-wallet.txt`, so a crash
//!   loses nothing), then the server's are written ([`vicelink_game::cash`]).
//! - Money that leaves the game's wallet on a server (a shop, a fine) is told to the server
//!   (`/spent <n>`, `caps::WALLET`); the server's answer sets the wallet again. Money the game
//!   adds (a pickup, a robbery) is not the server's: the wallet goes back to the server's amount.
//!   A server without `caps::WALLET` never hears of spending: the wallet goes back as well.
//! - After leaving (and on the next start after a crash) each character's story amounts are put
//!   back the next time that character is ours.
//! - Every try is bounded: a write the game refuses [`MAX_TRIES`] times waits for the next balance.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use vicelink_game::cash;
use vicelink_game::entity::GameThread;

pub const FILE_NAME: &str = "story-wallet.txt";
const EVERY: Duration = Duration::from_secs(1);
pub const MAX_TRIES: u32 = 10;

type Money = (i64, i64);

#[derive(Default)]
struct State {
    /// Story amounts by inventory id, until put back.
    story: BTreeMap<u32, Money>,
    path: Option<PathBuf>,
    /// The inventory and the amounts we last saw after our own write (`None`: not written yet).
    inv: Option<u32>,
    written: Option<Money>,
    report: bool,
    lines: Vec<String>,
    next: Option<Instant>,
    tries: u32,
    /// The target the tries are for (a new one starts them over).
    tries_for: Option<Option<Money>>,
}

/// The HUD script's money field once found (used from the script thread too).
static DISPLAY_FIELD: AtomicUsize = AtomicUsize::new(0);
/// Crash-marker names ([`crate::crash_guard`]).
const GUARD_MONEY: &str = "wallet-money";
const GUARD_SCREEN: &str = "wallet-screen";

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// Loads the story amounts left by a crash (once, at start).
pub fn init(data_dir: &std::path::Path) {
    let path = data_dir.join(FILE_NAME);
    let story = parse(&std::fs::read_to_string(&path).unwrap_or_default());
    with(|s| {
        s.story = story;
        s.path = Some(path);
    });
}

/// Whether the server hears `/spent` (`caps::WALLET`).
pub fn on_connected(report: bool) {
    with(|s| {
        s.report = report;
        s.written = None;
        s.tries = 0;
    });
}

/// `/spent` lines for the server, taken by the players module.
pub fn take_lines() -> Vec<String> {
    with(|s| std::mem::take(&mut s.lines))
}

fn parse(text: &str) -> BTreeMap<u32, Money> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let inv = u32::from_str_radix(w.next()?, 16).ok()?;
            let cash: i64 = w.next()?.parse().ok()?;
            let bank: i64 = w.next()?.parse().ok()?;
            (cash >= 0 && bank >= 0).then_some((inv, (cash.min(cash::MAX_BALANCE), bank.min(cash::MAX_BALANCE))))
        })
        .collect()
}

fn format(story: &BTreeMap<u32, Money>) -> String {
    story.iter().map(|(i, (c, b))| format!("{i:08X} {c} {b}\n")).collect()
}

fn save(s: &State) {
    let Some(p) = &s.path else { return };
    let r = if s.story.is_empty() { std::fs::remove_file(p).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) } else { std::fs::write(p, format(&s.story)) };
    if let Err(e) = r {
        note(format!("[wallet] could not save {FILE_NAME}: {e}"));
    }
}

fn note(line: String) {
    if let Some(l) = crate::diag::log() {
        l.info(line);
    }
}

/// What to do this second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    /// Keep the game's amounts as the story's, then write the server's.
    KeepStory(Money),
    Write(Money),
    /// Money left the game's wallet: tell the server (the game's amounts are now ours to compare).
    Spent(i64),
    /// Put the story amounts back.
    Restore(Money),
}

fn decide(target: Option<Money>, game: Money, story: Option<Money>, written: Option<Money>, report: bool) -> Step {
    let Some(t) = target else {
        return match story {
            Some(s) => Step::Restore(s),
            None => Step::Nothing,
        };
    };
    if story.is_none() {
        return Step::KeepStory(game);
    }
    let Some(w) = written else { return Step::Write(t) };
    if game == w {
        return if t == w { Step::Nothing } else { Step::Write(t) };
    }
    // Net change, so moving money between wallet and bank in the game is no spend.
    let spent = (w.0 + w.1) - (game.0 + game.1);
    if spent > 0 && report { Step::Spent(spent) } else { Step::Write(t) }
}

/// Once a second on the game thread, connected or not.
pub fn tick(gt: &GameThread, base: u64, now: Instant) {
    let due = with(|s| {
        let due = s.next.is_none_or(|n| now >= n);
        if due {
            s.next = Some(now + EVERY);
        }
        due
    });
    if due {
        crate::safety::guard("wallet", || step(gt, base));
    }
}

fn step(gt: &GameThread, base: u64) {
    if cash::resolve(base).is_err() {
        return;
    }
    let target = crate::economy::balance();
    if target.is_none() && with(|s| s.story.is_empty()) {
        return; // story play with nothing to put back: the game's money is left alone
    }
    let (Some(inv), Some(game)) = (cash::inventory_id(gt, base), cash::totals(gt, base)) else { return };
    with(|s| {
        if s.inv != Some(inv) {
            s.inv = Some(inv);
            s.written = None;
        }
        if s.tries_for != Some(target) {
            s.tries_for = Some(target);
            s.tries = 0;
        }
        if s.tries >= MAX_TRIES {
            return;
        }
        match decide(target, game, s.story.get(&inv).copied(), s.written, s.report) {
            Step::Nothing => {}
            Step::KeepStory(m) => {
                s.story.insert(inv, m);
                save(s);
                note(format!("[wallet] story money kept: cash {} bank {}", m.0, m.1));
            }
            Step::Write(t) => {
                write(gt, base, s, game, t);
            }
            Step::Spent(n) => {
                s.lines.push(format!("/spent {n}"));
                s.written = Some(game);
                note(format!("[wallet] {n} left the game's wallet: told the server"));
            }
            Step::Restore(m) => {
                if game == m || write(gt, base, s, game, m) {
                    s.story.remove(&inv);
                    s.written = None;
                    save(s);
                    note(format!("[wallet] story money back: cash {} bank {}", m.0, m.1));
                }
            }
        }
    });
}

/// Sets both amounts; `true` when the game holds them after.
fn write(gt: &GameThread, base: u64, s: &mut State, before: Money, t: Money) -> bool {
    let Some((w, b)) = crate::crash_guard::run(GUARD_MONEY, || (cash::set(gt, base, cash::WALLET, t.0), cash::set(gt, base, cash::BANK, t.1))) else {
        if s.tries == 0 {
            note("[wallet] writing the game's money is turned off after a crash: the server's money stays on the server only".into());
        }
        s.tries = MAX_TRIES;
        return false;
    };
    let after = cash::totals(gt, base);
    let ok = after == Some(t);
    if let Some(a) = after {
        s.written = Some(a);
        if a != before {
            show(base, before, a);
        }
    }
    if !ok {
        s.tries += 1;
        if s.tries >= MAX_TRIES {
            note(format!("[wallet] gave up setting cash {} bank {} after {MAX_TRIES} tries (wallet: {w:?}, bank: {b:?}); waiting for the next balance", t.0, t.1));
        }
    }
    ok
}

/// The new amounts on the game's screen: on the script thread (the UI is told at once) when the
/// hook is there, else plain writes the screen picks up the next time it draws money.
fn show(base: u64, before: Money, a: Money) {
    let queued = !crate::crash_guard::is_off(GUARD_SCREEN)
        && crate::script_thread::ensure(base)
        && crate::script_thread::later(move |_| {
            let shown = crate::crash_guard::run(GUARD_SCREEN, || {
                let mut field = DISPLAY_FIELD.load(Ordering::Acquire);
                let shown = cash::refresh_display(base, before, &mut field, true);
                DISPLAY_FIELD.store(field, Ordering::Release);
                shown
            });
            note(format!("[wallet] wallet {} bank {} ({}, on the script thread)", a.0, a.1, shown.unwrap_or("turned off after a crash")));
        });
    if !queued {
        let mut field = DISPLAY_FIELD.load(Ordering::Acquire);
        let shown = cash::refresh_display(base, before, &mut field, false);
        DISPLAY_FIELD.store(field, Ordering::Release);
        note(format!("[wallet] wallet {} bank {} ({shown})", a.0, a.1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn story_first_then_server_money_then_back() {
        let story = (500, 9000);
        assert_eq!(decide(Some((100, 0)), story, None, None, true), Step::KeepStory(story));
        assert_eq!(decide(Some((100, 0)), story, Some(story), None, true), Step::Write((100, 0)));
        assert_eq!(decide(Some((100, 0)), (100, 0), Some(story), Some((100, 0)), true), Step::Nothing);
        assert_eq!(decide(Some((150, 0)), (100, 0), Some(story), Some((100, 0)), true), Step::Write((150, 0)), "a new balance");
        assert_eq!(decide(None, (150, 0), Some(story), Some((150, 0)), true), Step::Restore(story));
        assert_eq!(decide(None, story, None, None, true), Step::Nothing, "nothing kept: the story's own");
    }

    #[test]
    fn spending_is_told_and_gains_go_back() {
        let s = Some((1, 1));
        assert_eq!(decide(Some((100, 50)), (70, 50), s, Some((100, 50)), true), Step::Spent(30));
        assert_eq!(decide(Some((100, 50)), (70, 50), s, Some((100, 50)), false), Step::Write((100, 50)), "an old server: back");
        assert_eq!(decide(Some((100, 50)), (300, 50), s, Some((100, 50)), true), Step::Write((100, 50)), "a pickup is not the server's");
        assert_eq!(decide(Some((100, 50)), (50, 100), s, Some((100, 50)), true), Step::Write((100, 50)), "wallet to bank is no spend");
    }

    #[test]
    fn the_file_keeps_each_character() {
        let mut m = BTreeMap::new();
        m.insert(0x1234, (5, 6));
        m.insert(0xD000_0001, (0, 999_999_999));
        assert_eq!(parse(&format(&m)), m);
        assert!(parse("zz 1 2\n12 -1 3\n12 1\n").is_empty(), "broken lines are skipped");
    }
}

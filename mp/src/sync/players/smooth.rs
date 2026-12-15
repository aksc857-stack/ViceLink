// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-remote-player smoothness counters written to the main log every [`SMOOTH_LOG_INTERVAL`],
//! so a shared log shows *why* a player looked jerky: missing updates (network), large position
//! error (prediction), or snaps (teleports), plus the playback timing and what the sender was doing
//! (an idle sender only sends 5 Hz heartbeats, so its low rate is not a network problem).

use std::time::{Duration, Instant};

use super::track::{SenderMode, TrackStats};

/// How often each remote player's smoothness line is written.
pub const SMOOTH_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// A gap over this is a visible stutter (>= 7 missed updates at 30 Hz).
pub const STUTTER_GAP: Duration = Duration::from_millis(250);

/// Within this distance the server relays every state (`StateRelayTiers::full_m`, default 60 m);
/// farther, it thins them on purpose. shortcut: the server's default, a server with other tiers
/// shows some planned gaps as stutters.
pub const FULL_RATE_M: f32 = 60.0;

/// Why a gap over [`STUTTER_GAP`] was expected rather than a network stutter (0.21.0: in the
/// 0.20.1 logs every gap over 4 s was one of these, so the old line looked far worse than play).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapCause {
    /// Nothing explains it: counted as a stutter.
    Unexplained,
    /// Our own game stood (pause menu, loading, a long frame): we could not read what came.
    OurGameStood,
    /// Their game is paused: it sends one state a second on purpose.
    TheyPaused,
    /// Farther than [`FULL_RATE_M`]: the server thins their states on purpose.
    FarAway,
}

#[derive(Clone, Debug, Default)]
pub struct SmoothStats {
    states: u32,
    last_rx: Option<Instant>,
    max_gap: Duration,
    /// Unexplained gaps over [`STUTTER_GAP`]: visible stutter.
    long_gaps: u32,
    /// Expected gaps over [`STUTTER_GAP`]: our game stood, they were paused, far away.
    expected: [u32; 3],
    teleports: u32,
    err_sum: f32,
    err_max: f32,
    err_n: u32,
    /// Updates while the sender was idle / moving on foot / in a vehicle.
    modes: [u32; 3],
    window_start: Option<Instant>,
    /// Copy shots this window: played, most in one frame, not played, lost during a get-out,
    /// played while the copy's hand did not hold that gun (0.21.0).
    shots: [u32; 5],
    /// Frames the pose was written at the skeleton build, held (past the newest pose), not yet
    /// learned, and handed back after our hit (0.21.0).
    pose: [u32; 4],
    /// Frames the pose was not written, by [`PoseSkip`].
    pose_skip: [u32; PoseSkip::COUNT],
    gun: GapStat,
    /// Frames the copy sat in another seat than the player, the longest run in ms, seat changes.
    seat_off: u32,
    seat_off_longest: Duration,
    seat_off_since: Option<Instant>,
    seat_off_logged: bool,
    seat_changes: u32,
}

/// A copy in another seat than its player this long gets its own `[seat]` line.
pub const SEAT_OFF_LOG: Duration = Duration::from_secs(1);

/// Why a copy's pose was not written this frame (0.21.0, for the `[smooth]` line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoseSkip {
    /// The skeleton-build hooks are not installed.
    NoHooks,
    /// The copy is hidden in a car or its clothes are being changed.
    Hidden,
    /// No pose from this player yet (or none recent).
    NoPose,
    /// They play another model than the copy has.
    OtherModel,
    /// Same model, another rig print (bone numbers would mean other bones).
    OtherRig,
    /// The copy's skeleton could not be read.
    NoSkeleton,
}

impl PoseSkip {
    pub const COUNT: usize = 6;
    const NAMES: [&'static str; Self::COUNT] = ["no hooks", "hidden", "no pose", "other model", "other rig", "no skeleton"];
}

/// Distance between a gun and the hand holding it (metres): average, largest, samples.
#[derive(Clone, Copy, Debug, Default)]
pub struct GapStat {
    sum: f32,
    max: f32,
    n: u32,
}

impl GapStat {
    pub fn add(&mut self, m: f32) {
        if m.is_finite() {
            self.sum += m;
            self.max = self.max.max(m);
            self.n += 1;
        }
    }
    fn text(&self, who: &str) -> String {
        if self.n == 0 {
            return String::new();
        }
        format!(", gun to {who} hand avg {:.2} m max {:.2} m ({} looks)", self.sum / self.n as f32, self.max, self.n)
    }
}

impl SmoothStats {
    /// A new state arrived from this player.
    /// `cause`: what explains a long gap before this state, if anything.
    pub fn on_state(&mut self, now: Instant, mode: SenderMode, cause: GapCause) {
        self.modes[mode as usize] += 1;
        self.window_start.get_or_insert(now);
        if let Some(prev) = self.last_rx {
            let gap = now.saturating_duration_since(prev);
            match (gap > STUTTER_GAP, cause) {
                (false, _) | (true, GapCause::Unexplained) => {
                    self.max_gap = self.max_gap.max(gap);
                    self.long_gaps += u32::from(gap > STUTTER_GAP);
                }
                (true, GapCause::OurGameStood) => self.expected[0] += 1,
                (true, GapCause::TheyPaused) => self.expected[1] += 1,
                (true, GapCause::FarAway) => self.expected[2] += 1,
            }
        }
        self.last_rx = Some(now);
        self.states += 1;
    }

    /// Distance between the copy and where the player really is, this frame.
    pub fn on_error(&mut self, err_m: f32) {
        if err_m.is_finite() {
            self.err_sum += err_m;
            self.err_max = self.err_max.max(err_m);
            self.err_n += 1;
        }
    }

    /// Shots of this player's copy in one frame (`skipped`: lost while it gets out of a car).
    pub fn on_shots(&mut self, played: u16, dropped: u16, skipped: u16) {
        self.shots[0] += u32::from(played);
        self.shots[1] = self.shots[1].max(u32::from(played));
        self.shots[2] += u32::from(dropped);
        self.shots[3] += u32::from(skipped);
    }

    /// Shots played while the copy held another gun or none: the game then fires from a stand-in
    /// gun object of its own instead of the copy's (exe `0x19C5DB0` -> `0x694D10`).
    pub fn on_shots_without_gun(&mut self, n: u16) {
        self.shots[4] += u32::from(n);
    }

    pub fn on_teleport(&mut self) {
        self.teleports += 1;
    }

    /// The pose was written this frame; `holding`: past the newest pose; `learned`: the rig's
    /// driven bones are known (before that nothing is written); `handed_back`: our hit's reaction.
    pub fn on_pose(&mut self, holding: bool, learned: bool, handed_back: bool) {
        self.pose[0] += 1;
        self.pose[1] += u32::from(holding);
        self.pose[2] += u32::from(!learned);
        self.pose[3] += u32::from(handed_back);
    }

    pub fn on_pose_skip(&mut self, why: PoseSkip) {
        self.pose_skip[why as usize] += 1;
    }

    /// Gun to the copy's weapon hand, while it holds one.
    pub fn on_gun_gap(&mut self, m: f32) {
        self.gun.add(m);
    }

    /// Whether the copy sits where the player does (`None`: not looked at this frame), and
    /// whether the player's seat changed. Returns `true` once a mismatch passes [`SEAT_OFF_LOG`].
    pub fn on_seat(&mut self, now: Instant, matches: Option<bool>, changed: bool) -> bool {
        self.seat_changes += u32::from(changed);
        match matches {
            Some(true) => {
                self.seat_off_logged = false;
                if let Some(since) = self.seat_off_since.take() {
                    self.seat_off_longest = self.seat_off_longest.max(now.saturating_duration_since(since));
                }
                false
            }
            Some(false) => {
                self.seat_off += 1;
                let since = *self.seat_off_since.get_or_insert(now);
                let off = now.saturating_duration_since(since);
                let crossed = off >= SEAT_OFF_LOG && !self.seat_off_logged;
                self.seat_off_logged |= crossed;
                crossed
            }
            None => false,
        }
    }

    /// The summary line when the window is over (then starts a new window).
    pub fn line_due(&mut self, now: Instant, who: impl FnOnce() -> String, t: TrackStats) -> Option<String> {
        let start = self.window_start?;
        let secs = now.saturating_duration_since(start).as_secs_f32();
        if secs < SMOOTH_LOG_INTERVAL.as_secs_f32() {
            return None;
        }
        let avg_err = if self.err_n > 0 { self.err_sum / self.err_n as f32 } else { 0.0 };
        let pct = |n: u32| n * 100 / self.states.max(1);
        let shots = if self.shots == [0; 5] {
            String::new()
        } else {
            format!(
                ", shots played {} (most in one frame {}, {} without that gun in the copy's hand), not played {}, lost while getting out {}",
                self.shots[0], self.shots[1], self.shots[4], self.shots[2], self.shots[3]
            )
        };
        let pose = if self.pose[0] == 0 && self.pose_skip == [0; PoseSkip::COUNT] {
            String::new()
        } else {
            let skips: Vec<String> = PoseSkip::NAMES
                .iter()
                .zip(self.pose_skip)
                .filter(|(_, n)| *n > 0)
                .map(|(name, n)| format!("{name} {n}"))
                .collect();
            format!(
                ", pose written {} frames (held {}, rig not learned {}, handed back after our hit {}), not written: {}",
                self.pose[0],
                self.pose[1],
                self.pose[2],
                self.pose[3],
                if skips.is_empty() { "0".to_owned() } else { skips.join(", ") }
            )
        };
        let gun = self.gun.text("copy's");
        let seat = if self.seat_off == 0 && self.seat_changes == 0 {
            String::new()
        } else {
            let open = self.seat_off_since.map_or(Duration::ZERO, |s| now.saturating_duration_since(s));
            format!(
                ", seat changes {}, frames in another seat {} (longest {} ms)",
                self.seat_changes,
                self.seat_off,
                self.seat_off_longest.max(open).as_millis()
            )
        };
        let expected = if self.expected == [0; 3] {
            String::new()
        } else {
            format!(
                ", expected gaps (not counted): our game stood {}, they were paused {}, far away {}",
                self.expected[0], self.expected[1], self.expected[2]
            )
        };
        let line = format!(
            "[smooth] {}: {:.1} updates/s, longest gap {} ms, stutters(>250ms) {}{expected}, copy error avg {avg_err:.2} m max {:.2} m, teleports {}, buffer delay {:.0} ms, interval {:.0} ms, late {:.0} ms, clock offset {:.0} ms, sender idle {}% moving {}% vehicle {}%{shots}{pose}{gun}{seat}",
            who(),
            self.states as f32 / secs.max(0.001),
            self.max_gap.as_millis(),
            self.long_gaps,
            self.err_max,
            self.teleports,
            t.delay_ms,
            t.interval_ms,
            t.late_ms,
            t.offset_ms,
            pct(self.modes[0]),
            pct(self.modes[1]),
            pct(self.modes[2]),
        );
        *self = Self { last_rx: self.last_rx, window_start: Some(now), seat_off_since: self.seat_off_since.map(|_| now), ..Self::default() };
        Some(line)
    }
}

/// Our own side for the `[smooth] us` line: frames where our game stood (a hitch freezes every
/// copy here and stops our sends there) and gaps between our sends.
#[derive(Clone, Debug, Default)]
pub struct LocalSmooth {
    window_start: Option<Instant>,
    hitches: u32,
    longest_hitch: Duration,
    last_send: Option<Instant>,
    send_gaps: u32,
    longest_send_gap: Duration,
    /// Our own gun to hand: the baseline for the copies' numbers (0.21.0).
    pub gun: GapStat,
    /// Bones we sent (learned animated set or the fallback), positions, sends (0.21.0).
    pose_sends: u32,
    pose_bones: u32,
    pose_places: u32,
    pose_fallback: u32,
}

/// A stand this long is a pause (logged by `[pause]`), not a hitch (`coop::PAUSED_AFTER_MS`).
const PAUSE_STAND: Duration = Duration::from_secs(1);

impl LocalSmooth {
    /// Time since our previous frame.
    pub fn on_frame(&mut self, now: Instant, gap: Duration) {
        self.window_start.get_or_insert(now);
        if gap > STUTTER_GAP && gap < PAUSE_STAND {
            self.hitches += 1;
            self.longest_hitch = self.longest_hitch.max(gap);
        }
    }

    /// We sent our state.
    pub fn on_send(&mut self, now: Instant) {
        if let Some(prev) = self.last_send.replace(now) {
            let gap = now.saturating_duration_since(prev);
            if gap > STUTTER_GAP && gap < PAUSE_STAND {
                self.send_gaps += 1;
                self.longest_send_gap = self.longest_send_gap.max(gap);
            }
        }
    }

    /// We sent a pose of `bones` turns and `places` places; `learned`: our rig's animated bones.
    pub fn on_pose_sent(&mut self, bones: usize, places: usize, learned: bool) {
        self.pose_sends += 1;
        self.pose_bones += bones as u32;
        self.pose_places += places as u32;
        self.pose_fallback += u32::from(!learned);
    }

    pub fn line_due(&mut self, now: Instant) -> Option<String> {
        let start = self.window_start?;
        if now.saturating_duration_since(start) < SMOOTH_LOG_INTERVAL {
            return None;
        }
        let line = format!(
            "[smooth] us: our game hitched {} times (longest {} ms; pauses over 1 s not counted), our sends: {} gaps over 250 ms (longest {} ms){}{}",
            self.hitches,
            self.longest_hitch.as_millis(),
            self.send_gaps,
            self.longest_send_gap.as_millis(),
            if self.pose_sends == 0 {
                String::new()
            } else {
                let n = self.pose_sends as f32;
                format!(
                    ", poses sent {} (avg {:.0} bones, {:.1} places, {} before our rig was learned)",
                    self.pose_sends,
                    self.pose_bones as f32 / n,
                    self.pose_places as f32 / n,
                    self.pose_fallback
                )
            },
            self.gun.text("our"),
        );
        let (frame_writes, driver_steps, faults) = crate::pose::frame::counters();
        let line = if crate::pose::frame::hooked() {
            format!("{line}; skeleton build: {frame_writes} pose writes, {driver_steps} driver steps seen, {faults} faults caught (since start)")
        } else {
            line
        };
        *self = Self { last_send: self.last_send, window_start: Some(now), ..Self::default() };
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_reports_rate_gaps_error_and_resets() {
        let t0 = Instant::now();
        let mut s = SmoothStats::default();
        let t = TrackStats { interval_ms: 33.4, late_ms: 20.0, delay_ms: 120.0, offset_ms: -1500.0 };
        assert!(s.line_due(t0, || "sam".to_owned(), t).is_none(), "no window before the first state");
        for i in 0..30u64 {
            let mode = if i < 15 { SenderMode::Idle } else { SenderMode::Moving };
            s.on_state(t0 + Duration::from_millis(i * 33), mode, GapCause::Unexplained);
        }
        s.on_state(t0 + Duration::from_millis(29 * 33 + 400), SenderMode::InVehicle, GapCause::Unexplained); // one stutter
        s.on_error(0.5);
        s.on_error(1.5);
        s.on_teleport();
        s.on_shots(3, 1, 0);
        s.on_shots_without_gun(2);
        assert!(s.line_due(t0 + Duration::from_secs(10), || "sam".to_owned(), t).is_none());
        let line = s.line_due(t0 + SMOOTH_LOG_INTERVAL, || "sam".to_owned(), t).expect("due");
        assert!(line.contains("longest gap 400 ms"), "{line}");
        assert!(line.contains("shots played 3 (most in one frame 3, 2 without that gun in the copy's hand), not played 1"), "{line}");
        assert!(line.contains("stutters(>250ms) 1"), "{line}");
        assert!(line.contains("avg 1.00 m max 1.50 m, teleports 1, buffer delay 120 ms"), "{line}");
        assert!(
            line.contains("interval 33 ms, late 20 ms, clock offset -1500 ms, sender idle 48% moving 48% vehicle 3%"),
            "{line}"
        );
        assert!(s.line_due(t0 + SMOOTH_LOG_INTERVAL + Duration::from_secs(1), || "sam".to_owned(), t).is_none(), "reset");
    }

    #[test]
    fn our_hitches_and_send_gaps_skip_pauses() {
        let t0 = Instant::now();
        let mut s = LocalSmooth::default();
        s.on_frame(t0, Duration::from_millis(16));
        s.on_frame(t0, Duration::from_millis(400));
        s.on_frame(t0, Duration::from_secs(5)); // a pause
        s.on_send(t0);
        s.on_send(t0 + Duration::from_millis(600));
        s.on_send(t0 + Duration::from_millis(9_000)); // after a pause
        assert!(s.line_due(t0 + Duration::from_secs(10)).is_none());
        let line = s.line_due(t0 + SMOOTH_LOG_INTERVAL).expect("due");
        assert!(line.contains("hitched 1 times (longest 400 ms;"), "{line}");
        assert!(line.contains("our sends: 1 gaps over 250 ms (longest 600 ms)"), "{line}");
    }

    #[test]
    fn expected_gaps_are_listed_but_not_counted_as_stutters() {
        let t0 = Instant::now();
        let t = TrackStats { interval_ms: 33.0, late_ms: 0.0, delay_ms: 100.0, offset_ms: 0.0 };
        let mut s = SmoothStats::default();
        s.on_state(t0, SenderMode::Moving, GapCause::Unexplained);
        s.on_state(t0 + Duration::from_secs(35), SenderMode::Moving, GapCause::OurGameStood);
        s.on_state(t0 + Duration::from_secs(36), SenderMode::Idle, GapCause::TheyPaused);
        s.on_state(t0 + Duration::from_millis(38_500), SenderMode::InVehicle, GapCause::FarAway);
        s.on_state(t0 + Duration::from_millis(38_800), SenderMode::Moving, GapCause::Unexplained); // a real 300 ms one
        let line = s.line_due(t0 + Duration::from_secs(40), || "sam".to_owned(), t).expect("due");
        assert!(line.contains("longest gap 300 ms, stutters(>250ms) 1, expected gaps (not counted): our game stood 1, they were paused 1, far away 1, copy"), "{line}");
    }

    #[test]
    fn pose_gun_and_seat_numbers_reach_the_line() {
        let t0 = Instant::now();
        let mut s = SmoothStats::default();
        s.on_state(t0, SenderMode::Moving, GapCause::Unexplained);
        s.on_pose(true, true, false);
        s.on_pose(false, false, true);
        s.on_pose_skip(PoseSkip::OtherRig);
        s.on_gun_gap(0.04);
        s.on_gun_gap(0.10);
        assert!(!s.on_seat(t0, Some(false), true));
        assert!(s.on_seat(t0 + SEAT_OFF_LOG, Some(false), false), "logged once past a second");
        assert!(!s.on_seat(t0 + SEAT_OFF_LOG * 2, Some(false), false));
        let t = TrackStats { interval_ms: 33.0, late_ms: 0.0, delay_ms: 100.0, offset_ms: 0.0 };
        let line = s.line_due(t0 + SMOOTH_LOG_INTERVAL * 2, || "sam".to_owned(), t).unwrap();
        assert!(line.contains("pose written 2 frames (held 1, rig not learned 1, handed back after our hit 1), not written: other rig 1"), "{line}");
        assert!(line.contains("gun to copy's hand avg 0.07 m max 0.10 m (2 looks)"), "{line}");
        assert!(line.contains("seat changes 1, frames in another seat 3"), "{line}");
    }
}

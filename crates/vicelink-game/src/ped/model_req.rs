//! Leak-proof asynchronous ped model streaming request bookkeeping.
//!
//! Directly fixes the S4 A.2 bug where `COOP_MODELS_REQUESTED` pinned up to 32
//! `strRequest` tokens forever without calling `release_model_request`,
//! saturating streaming slots and blocking all further remote peer model loads.
//!
//! Every streaming token acquired via [`ModelStreamingOps::request_model`] is
//! guaranteed to be released via [`ModelStreamingOps::release_request`] on one
//! of four deterministic paths:
//! 1. Immediately when `is_loaded(mid)` becomes `true`;
//! 2. Immediately when the request expires (`now_ms - requested_at_ms >= timeout_ms`);
//! 3. Immediately if a duplicate/overflow request is rejected;
//! 4. On explicit [`ModelRequestBook::release_all`] (session leave / teardown).

use crate::ped::rvas::INVALID_MODEL_ID;

/// Default maximum simultaneous in-flight ped model streaming requests.
pub const DEFAULT_MAX_INFLIGHT_MODELS: usize = 64;
/// Default timeout (ms) before an unfinished model request token is released.
pub const DEFAULT_MODEL_TIMEOUT_MS: f64 = 5_000.0;
/// A model that failed (refused by the game, or its request expired) for this long, at least
/// [`MODEL_GIVE_UP_MIN_FAILS`] times and never became ready, is given up on (0.20.0).
pub const MODEL_GIVE_UP_AFTER_MS: f64 = 15_000.0;
pub const MODEL_GIVE_UP_MIN_FAILS: u32 = 3;
/// After giving up the book answers [`ModelPoll::GaveUp`] for this long without asking the
/// game; then one fresh round is allowed (a later spawn trigger may try once more).
pub const MODEL_GIVE_UP_COOLDOWN_MS: f64 = 60_000.0;
/// A failure record with no new failure for this long is forgotten (nobody asks any more).
const MODEL_FAIL_FORGET_MS: f64 = 30_000.0;
/// Failure records kept (oldest dropped first).
const MAX_FAIL_RECORDS: usize = 64;

/// Abstraction over the 4 game-thread streaming natives so the bookkeeping logic
/// can be exhaustively unit-tested without game memory.
pub trait ModelStreamingOps {
    /// Resolves a 64-bit model hash to its `fwModelId` (or `INVALID_MODEL_ID`).
    fn resolve_model_id(&mut self, hash64: u64) -> u32;
    /// Returns `true` if `fw_model_id` is currently resident in memory.
    fn is_loaded(&mut self, fw_model_id: u32) -> bool;
    /// Issues a streaming request for `fw_model_id` and returns its `strRequest` token.
    fn request_model(&mut self, fw_model_id: u32) -> u32;
    /// Releases an active `strRequest` token and zeros it.
    fn release_request(&mut self, token: &mut u32);
    /// `false` when the shared per-frame request budget is used up: ask again next frame
    /// ([`crate::streaming::take_request_budget`]; not a refusal).
    fn may_request(&mut self) -> bool {
        true
    }
}

/// Outcome of polling or requesting a ped model via [`ModelRequestBook::poll_or_request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPoll {
    /// Model is resident and ready to spawn with this `fwModelId`.
    Ready(u32),
    /// Async streaming request is active; caller should retry on a later frame.
    Loading { model_id: u32, newly_requested: bool },
    /// Model hash does not resolve to any valid `fwModelId`.
    InvalidModel,
    /// In-flight queue is at capacity (or this frame's request budget is used, or the game
    /// refused); caller may fall back or retry on a later frame.
    QueueFull,
    /// The model kept failing (see [`MODEL_GIVE_UP_AFTER_MS`]): stop asking and cancel with the
    /// reason. Answered for [`MODEL_GIVE_UP_COOLDOWN_MS`] without touching the game.
    GaveUp(&'static str),
}

#[derive(Clone, Copy, Debug)]
struct FailRecord {
    hash64: u64,
    fails: u32,
    first_ms: f64,
    last_ms: f64,
    refused: bool,
    gave_up_at_ms: Option<f64>,
}

impl FailRecord {
    fn reason(&self) -> &'static str {
        if self.refused {
            "the game kept refusing the model request"
        } else {
            "the model never finished streaming in"
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct InflightEntry {
    hash64: u64,
    model_id: u32,
    token: u32,
    requested_at_ms: f64,
}

/// Diagnostic counters proving zero leaked `strRequest` tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelBookStats {
    pub active_requests: usize,
    pub total_requested: u64,
    /// Requests the game refused (would have been its fatal error 0x21 before 0.20.0).
    pub total_refused: u64,
    pub total_released: u64,
    pub total_ready: u64,
    pub total_expired: u64,
    /// Models given up on (each counts once per give-up).
    pub total_gave_up: u64,
}

/// Leak-proof table of in-flight `strRequest` ped model streaming handles.
#[derive(Debug)]
pub struct ModelRequestBook {
    inflight: Vec<InflightEntry>,
    max_inflight: usize,
    timeout_ms: f64,
    stats: ModelBookStats,
    fails: Vec<FailRecord>,
}

impl Default for ModelRequestBook {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_INFLIGHT_MODELS, DEFAULT_MODEL_TIMEOUT_MS)
    }
}

impl ModelRequestBook {
    /// Creates a new model request book with explicit capacity and expiry timeout.
    pub fn new(max_inflight: usize, timeout_ms: f64) -> Self {
        let cap = max_inflight.max(1);
        let timeout = if timeout_ms.is_finite() && timeout_ms > 0.0 {
            timeout_ms
        } else {
            DEFAULT_MODEL_TIMEOUT_MS
        };
        Self {
            inflight: Vec::with_capacity(cap.min(64)),
            max_inflight: cap,
            timeout_ms: timeout,
            stats: ModelBookStats::default(),
            fails: Vec::new(),
        }
    }

    /// Counts one failure of `hash64` at `now_ms` (`refused`: the game said no; else expired).
    fn note_fail(&mut self, hash64: u64, now_ms: f64, refused: bool) {
        if let Some(r) = self.fails.iter_mut().find(|r| r.hash64 == hash64) {
            r.fails = r.fails.saturating_add(1);
            r.last_ms = now_ms;
            r.refused = refused;
            return;
        }
        if self.fails.len() >= MAX_FAIL_RECORDS {
            self.fails.remove(0);
        }
        self.fails.push(FailRecord { hash64, fails: 1, first_ms: now_ms, last_ms: now_ms, refused, gave_up_at_ms: None });
    }

    /// `Some(reason)` while `hash64` is given up on; also decides the give-up itself.
    fn gave_up(&mut self, hash64: u64, now_ms: f64) -> Option<&'static str> {
        let pos = self.fails.iter().position(|r| r.hash64 == hash64)?;
        let r = &mut self.fails[pos];
        match r.gave_up_at_ms {
            Some(at) if now_ms - at < MODEL_GIVE_UP_COOLDOWN_MS => return Some(r.reason()),
            Some(_) => {
                // Cooldown over: one fresh round.
                self.fails.swap_remove(pos);
                return None;
            }
            None => {}
        }
        if now_ms - r.last_ms >= MODEL_FAIL_FORGET_MS {
            self.fails.swap_remove(pos);
            return None;
        }
        if r.fails >= MODEL_GIVE_UP_MIN_FAILS && now_ms - r.first_ms >= MODEL_GIVE_UP_AFTER_MS {
            r.gave_up_at_ms = Some(now_ms);
            self.stats.total_gave_up += 1;
            return Some(r.reason());
        }
        None
    }

    fn clear_fails(&mut self, hash64: u64) {
        self.fails.retain(|r| r.hash64 != hash64);
    }

    /// Failures counted for `hash64` so far (for the give-up log line).
    pub fn failures(&self, hash64: u64) -> u32 {
        self.fails.iter().find(|r| r.hash64 == hash64).map_or(0, |r| r.fails)
    }

    #[inline]
    pub fn active_count(&self) -> usize {
        self.inflight.len()
    }

    #[inline]
    pub fn stats(&self) -> ModelBookStats {
        ModelBookStats {
            active_requests: self.inflight.len(),
            ..self.stats
        }
    }

    /// Returns `true` if `hash64` currently has an active in-flight request.
    pub fn is_loading(&self, hash64: u64) -> bool {
        self.inflight.iter().any(|e| e.hash64 == hash64)
    }

    /// Reaps any loaded or timed-out requests, releasing their `strRequest` tokens.
    pub fn reap(&mut self, now_ms: f64, ops: &mut impl ModelStreamingOps) -> usize {
        let mut released = 0usize;
        let mut i = 0usize;
        while i < self.inflight.len() {
            let entry = self.inflight[i];
            let loaded = ops.is_loaded(entry.model_id);
            let expired = now_ms - entry.requested_at_ms >= self.timeout_ms;
            if loaded || expired {
                let mut removed = self.inflight.swap_remove(i);
                ops.release_request(&mut removed.token);
                self.stats.total_released += 1;
                if loaded {
                    self.stats.total_ready += 1;
                    self.clear_fails(entry.hash64);
                } else {
                    self.stats.total_expired += 1;
                    self.note_fail(entry.hash64, now_ms, false);
                }
                released += 1;
            } else {
                i += 1;
            }
        }
        released
    }

    /// Polls `hash64` for readiness, requesting it asynchronously if not yet
    /// resident and always releasing `strRequest` tokens once loaded or expired.
    pub fn poll_or_request(
        &mut self,
        hash64: u64,
        now_ms: f64,
        ops: &mut impl ModelStreamingOps,
    ) -> ModelPoll {
        // Always reap expired/completed requests first so slots never stall.
        self.reap(now_ms, ops);

        if hash64 == 0 {
            return ModelPoll::InvalidModel;
        }
        let mid = ops.resolve_model_id(hash64);
        if (mid & INVALID_MODEL_ID) == INVALID_MODEL_ID {
            return ModelPoll::InvalidModel;
        }

        if ops.is_loaded(mid) {
            // Release any lingering token for this model ID right away.
            let mut i = 0usize;
            while i < self.inflight.len() {
                if self.inflight[i].model_id == mid {
                    let mut removed = self.inflight.swap_remove(i);
                    ops.release_request(&mut removed.token);
                    self.stats.total_released += 1;
                    self.stats.total_ready += 1;
                } else {
                    i += 1;
                }
            }
            self.clear_fails(hash64);
            return ModelPoll::Ready(mid);
        }

        // A model that is resident is Ready above even after a give-up; else stop asking.
        if let Some(reason) = self.gave_up(hash64, now_ms) {
            return ModelPoll::GaveUp(reason);
        }

        if let Some(existing) = self.inflight.iter().find(|e| e.model_id == mid) {
            return ModelPoll::Loading {
                model_id: existing.model_id,
                newly_requested: false,
            };
        }

        if self.inflight.len() >= self.max_inflight || !ops.may_request() {
            return ModelPoll::QueueFull;
        }

        let mut token = ops.request_model(mid);
        if token & 0x3FFF == 0 {
            // Refused (no request slot or no model info): retry on a later frame (0.20.0;
            // the game's own request stopped the game here), up to the give-up bound.
            self.stats.total_refused += 1;
            self.note_fail(hash64, now_ms, true);
            if let Some(reason) = self.gave_up(hash64, now_ms) {
                return ModelPoll::GaveUp(reason);
            }
            return ModelPoll::QueueFull;
        }
        self.stats.total_requested += 1;

        // If the engine already satisfied it synchronously, release immediately!
        if ops.is_loaded(mid) {
            ops.release_request(&mut token);
            self.stats.total_released += 1;
            self.stats.total_ready += 1;
            self.clear_fails(hash64);
            return ModelPoll::Ready(mid);
        }

        self.inflight.push(InflightEntry {
            hash64,
            model_id: mid,
            token,
            requested_at_ms: now_ms,
        });
        ModelPoll::Loading {
            model_id: mid,
            newly_requested: true,
        }
    }

    /// Cancels and releases a single model's in-flight request (if any).
    pub fn cancel(&mut self, hash64: u64, ops: &mut impl ModelStreamingOps) -> bool {
        if let Some(pos) = self.inflight.iter().position(|e| e.hash64 == hash64) {
            let mut removed = self.inflight.swap_remove(pos);
            ops.release_request(&mut removed.token);
            self.stats.total_released += 1;
            true
        } else {
            false
        }
    }

    /// Releases every outstanding streaming token (call on session teardown / leave).
    pub fn release_all(&mut self, ops: &mut impl ModelStreamingOps) -> usize {
        let n = self.inflight.len();
        self.fails.clear();
        for mut entry in self.inflight.drain(..) {
            ops.release_request(&mut entry.token);
            self.stats.total_released += 1;
        }
        n
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Model requests that can fail without stopping the game (0.20.0).
//!
//! `request_model_by_id` (`0x03B25440`, 1.0.2.1) does three things, read in the exe:
//!
//! ```text
//! token = 0
//! if model_id is the invalid id: return
//! 0x007A0F90(&token, &model_id, &ctx@0x0AAEB6EC, &0u32, 9, 1, 0, &zero_vec4)   // create the request
//! if !0x051E7FF0(&token): 0x059634C0(0x21)                                    // check it, else FATAL
//! ```
//!
//! `0x059634C0` is the game's fatal error: it loops showing error 0x21 and never returns, the
//! frame stops and the game's own 30 s watchdog closes the game. A co-op tester's two crashes
//! (2026-12-14, larp stall dumps) were exactly that, called from a player copy and a vehicle
//! copy. The request fails when the model's slot is not in use (`0x04E929D0` gives no model
//! info) or the game hands out no request slot (`0x02364B20` returns 0).
//!
//! [`request_model`] does the same create and check and returns `None` instead of the fatal.
//! `0x051E7FF0` is also what `has_model_loaded` (`0x03B254C0`) jumps to.

use crate::ped::rvas::resolve_rva;
use crate::rva::RvaTable;

pub const RVA_STREAM_REQUEST_CREATE: u64 = 0x007A_0F90;
pub const RVA_STREAM_REQUEST_CONTEXT: u64 = 0x0AAE_B6EC;
pub const RVA_STREAM_REQUEST_VALID: u64 = 0x051E_7FF0;

/// The 16-byte zero vector the game passes (its stack copy is 16-aligned).
#[repr(C, align(16))]
struct Vec4([f32; 4]);

/// Requests `model_id` like `request_model_by_id` but never reaches the game's fatal error.
/// `Some(token)`: a request the game accepted (release it as usual). `None`: refused (no model
/// info for that id, or no free request slot): try again later; nothing to release.
// shortcut: a token that was created but failed the check is not released (the game never
// reaches that state itself, so releasing it is unproven); it can leak one slot, rare.
pub fn request_model(base: u64, rvas: &RvaTable, model_id: u32) -> Option<u32> {
    request_model_at(base, StreamRvas::resolve(rvas), model_id)
}

/// The three RVAs [`request_model`] uses, resolved once (`rvas.json` may override them).
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamRvas {
    pub create: u64,
    pub ctx: u64,
    pub valid: u64,
}

impl StreamRvas {
    pub fn resolve(rvas: &RvaTable) -> Self {
        Self {
            create: resolve_rva(rvas, "stream_request_create", RVA_STREAM_REQUEST_CREATE),
            ctx: resolve_rva(rvas, "stream_request_context", RVA_STREAM_REQUEST_CONTEXT),
            valid: resolve_rva(rvas, "stream_request_valid", RVA_STREAM_REQUEST_VALID),
        }
    }
}

/// [`request_model`] with the RVAs already resolved.
pub fn request_model_at(base: u64, r: StreamRvas, model_id: u32) -> Option<u32> {
    let StreamRvas { create, ctx, valid } = r;
    if base == 0 || create == 0 || ctx == 0 || valid == 0 || (!model_id & 0x3F_FFFF) == 0 {
        return None;
    }
    let mut token = 0u32;
    let id = model_id;
    let zero = 0u32;
    let vec = Vec4([0.0; 4]);
    // SAFETY: the exact call `request_model_by_id` makes (see the module docs), on the same
    // (game) thread our callers already use for it.
    let create_fn: extern "system" fn(*mut u32, *const u32, u64, *const u32, u8, u8, u8, *const Vec4) =
        unsafe { core::mem::transmute((base + create) as usize) };
    create_fn(&mut token, &id, base + ctx, &zero, 9, 1, 0, &vec);
    // SAFETY: `has_model_loaded`'s own body; reads the token only.
    let valid_fn: extern "system" fn(*const u32) -> u8 = unsafe { core::mem::transmute((base + valid) as usize) };
    (valid_fn(&token) != 0).then_some(token)
}

/// New model requests allowed in one [`REQUEST_WINDOW`] across every spawner (players, NPCs,
/// character, mirror, vehicle cheat fallback): a burst of copies never asks the game for many
/// models in one frame (0.20.0; the two co-op crashes came from such bursts).
pub const MAX_REQUESTS_PER_WINDOW: u32 = 4;
/// About one frame at 60 fps (at lower rates every frame gets its own window).
pub const REQUEST_WINDOW: std::time::Duration = std::time::Duration::from_millis(16);

/// The shared per-frame request budget (pure; [`take_request_budget`] keeps the global one).
#[derive(Clone, Copy, Debug, Default)]
pub struct RequestBudget {
    window_start: Option<std::time::Instant>,
    used: u32,
}

impl RequestBudget {
    /// `true` (and counted) when one more request fits the current window.
    pub fn take(&mut self, now: std::time::Instant) -> bool {
        if self.window_start.is_none_or(|t| now.saturating_duration_since(t) >= REQUEST_WINDOW) {
            self.window_start = Some(now);
            self.used = 0;
        }
        if self.used >= MAX_REQUESTS_PER_WINDOW {
            return false;
        }
        self.used += 1;
        true
    }
}

static BUDGET: std::sync::Mutex<RequestBudget> =
    std::sync::Mutex::new(RequestBudget { window_start: None, used: 0 });

/// Takes one slot of the shared request budget. `false`: ask again on a later frame (this is not
/// a refusal by the game and must not count towards giving up).
pub fn take_request_budget() -> bool {
    BUDGET.lock().unwrap_or_else(|e| e.into_inner()).take(std::time::Instant::now())
}

#[cfg(test)]
mod tests {
    #[test]
    fn request_budget_caps_a_burst_and_refills_next_window() {
        let t0 = std::time::Instant::now();
        let mut b = super::RequestBudget::default();
        for _ in 0..super::MAX_REQUESTS_PER_WINDOW {
            assert!(b.take(t0));
        }
        assert!(!b.take(t0), "a burst in one frame is cut");
        assert!(!b.take(t0 + super::REQUEST_WINDOW / 2));
        assert!(b.take(t0 + super::REQUEST_WINDOW), "the next frame may ask again");
    }

    #[test]
    fn invalid_ids_and_missing_base_never_call_the_game() {
        let rvas = crate::rva::RvaTable::default();
        assert_eq!(super::request_model(0, &rvas, 5), None);
        assert_eq!(super::request_model(0x1000, &rvas, 0x3F_FFFF), None);
        assert_eq!(super::request_model(0x1000, &rvas, 0xFFFF_FFFF), None);
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! The host API a script may import (module `vicelink`). docs/SCRIPTING.md is the reference.
//!
//! Strings go through the script's exported `memory` as `(ptr, len)`. A range outside that
//! memory is a bug in the script: it traps, and the script is turned off with the reason.
//! Everything else answers with a code (`>= 0` fine, `< 0` one of the `E_*` below).

use std::time::{Duration, Instant};

use wasmi::{Caller, Error, Extern, Linker, StoreLimits};

use super::kv::{Kv, KvError};
use super::{Action, World};
use crate::Logger;

pub const E_PERMISSION: i32 = -1;
pub const E_RATE: i32 = -2;
pub const E_ARG: i32 = -3;
pub const E_PLAYER: i32 = -4;
pub const E_MONEY: i32 = -5;
pub const E_FULL: i32 = -6;
pub const E_MISSING: i32 = -7;
pub const E_UNSUPPORTED: i32 = -8;

/// Longest text a script may pass (chat, kick reason, log line), in bytes.
pub const MAX_TEXT: usize = 512;
/// Outgoing actions (chat, broadcast, money, teleport, kick) per script per second.
pub const ACTIONS_PER_SECOND: u32 = 20;
/// `log` lines per script per second.
pub const LOGS_PER_SECOND: u32 = 10;
pub const MAX_TIMERS: usize = 16;
pub const TIMER_MIN: Duration = Duration::from_millis(100);
pub const TIMER_MAX: Duration = Duration::from_secs(24 * 3600);
/// Largest `money_*` amount in one call (the economy's own cap per account).
pub const MAX_AMOUNT: i64 = 1_000_000_000_000;

/// Permissions a manifest may ask for.
pub const PERMISSIONS: [(&str, u8); 5] = [("chat", P_CHAT), ("economy", P_ECONOMY), ("teleport", P_TELEPORT), ("kick", P_KICK), ("timers", P_TIMERS)];
pub const P_CHAT: u8 = 1;
pub const P_ECONOMY: u8 = 2;
pub const P_TELEPORT: u8 = 4;
pub const P_KICK: u8 = 8;
pub const P_TIMERS: u8 = 16;

/// Names of the permissions in `bits`.
pub fn permission_names(bits: u8) -> Vec<&'static str> {
    PERMISSIONS.iter().filter(|(_, b)| bits & b != 0).map(|(n, _)| *n).collect()
}

/// Everything a script's calls can reach. One per script ([`wasmi::Store`] data).
pub struct HostState {
    pub name: String,
    pub logger: Logger,
    pub limits: StoreLimits,
    pub perms: u8,
    /// Set for the length of one event.
    pub world: World,
    pub now: Instant,
    /// Text arguments of the current event (`event_str`).
    pub strs: [String; 2],
    pub actions: Vec<Action>,
    pub kv: Kv,
    /// `(due, tag)`.
    pub timers: Vec<(Instant, i32)>,
    window: Instant,
    actions_in_window: u32,
    logs_in_window: u32,
    /// Calls refused for rate, kept for the console.
    pub rate_refused: u64,
    /// Permissions already warned about (once each).
    warned: u8,
    rng: u64,
}

impl HostState {
    pub fn new(name: &str, logger: Logger, limits: StoreLimits, perms: u8, kv: Kv, now: Instant) -> Self {
        use std::hash::{BuildHasher, RandomState};
        let rng = RandomState::new().hash_one(name) | 1;
        Self {
            name: name.to_owned(),
            logger,
            limits,
            perms,
            world: World::default(),
            now,
            strs: Default::default(),
            actions: Vec::new(),
            kv,
            timers: Vec::new(),
            window: now,
            actions_in_window: 0,
            logs_in_window: 0,
            rate_refused: 0,
            warned: 0,
            rng,
        }
    }

    fn roll_window(&mut self) {
        if self.now.saturating_duration_since(self.window) >= Duration::from_secs(1) {
            self.window = self.now;
            self.actions_in_window = 0;
            self.logs_in_window = 0;
        }
    }

    /// `0` when the call may go on, else the code to answer with.
    fn gate(&mut self, perm: u8, call: &str) -> i32 {
        if self.perms & perm == 0 {
            if self.warned & perm == 0 {
                self.warned |= perm;
                let want = permission_names(perm).join("");
                self.logger.warn(format!("[scripts] {}: {call} refused: the manifest does not ask for the '{want}' permission", self.name));
            }
            return E_PERMISSION;
        }
        self.roll_window();
        if self.actions_in_window >= ACTIONS_PER_SECOND {
            if self.rate_refused == 0 {
                self.logger.warn(format!("[scripts] {}: more than {ACTIONS_PER_SECOND} actions in a second; the rest are refused", self.name));
            }
            self.rate_refused += 1;
            return E_RATE;
        }
        self.actions_in_window += 1;
        0
    }

    fn next_random(&mut self) -> u64 {
        // xorshift64*: dice, not secrets.
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

type C<'a> = Caller<'a, HostState>;

fn memory(caller: &C<'_>, call: &str) -> Result<wasmi::Memory, Error> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| Error::new(format!("{call}: the script exports no memory")))
}

/// Bytes `[ptr, ptr + len)` of the script's memory; `Ok(None)` when `len` is over `max`.
fn read(caller: &C<'_>, call: &str, ptr: i32, len: i32, max: usize) -> Result<Option<Vec<u8>>, Error> {
    let (p, l) = (ptr as u32 as usize, len as u32 as usize);
    if l > max {
        return Ok(None);
    }
    let mem = memory(caller, call)?;
    match p.checked_add(l).and_then(|end| mem.data(caller).get(p..end)) {
        Some(b) => Ok(Some(b.to_vec())),
        None => Err(Error::new(format!("{call}: memory range {p}+{l} is outside the script's memory"))),
    }
}

/// UTF-8 text without control characters; `Ok(None)` = too long or not UTF-8.
fn read_text(caller: &C<'_>, call: &str, ptr: i32, len: i32) -> Result<Option<String>, Error> {
    Ok(read(caller, call, ptr, len, MAX_TEXT)?
        .and_then(|b| String::from_utf8(b).ok())
        .map(|s| s.chars().filter(|c| !c.is_control()).collect()))
}

/// Copies `bytes` (at most `cap` of them) to `ptr`; answers the full length.
fn write(caller: &mut C<'_>, call: &str, ptr: i32, cap: i32, bytes: &[u8]) -> Result<i32, Error> {
    if cap < 0 {
        return Ok(E_ARG);
    }
    let n = bytes.len().min(cap as usize);
    let p = ptr as u32 as usize;
    let mem = memory(caller, call)?;
    let Some(dst) = p.checked_add(n).and_then(|end| mem.data_mut(&mut *caller).get_mut(p..end)) else {
        return Err(Error::new(format!("{call}: memory range {p}+{n} is outside the script's memory")));
    };
    dst.copy_from_slice(&bytes[..n]);
    Ok(i32::try_from(bytes.len()).unwrap_or(i32::MAX))
}

fn player_id(id: i32) -> Option<u16> {
    u16::try_from(id).ok().filter(|&i| i != 0)
}

/// Defines every `vicelink` import. Anything else a module imports fails to link.
pub fn define(linker: &mut Linker<HostState>) -> Result<(), wasmi::errors::LinkerError> {
    const M: &str = "vicelink";

    linker.func_wrap(M, "log", |mut caller: C<'_>, ptr: i32, len: i32| -> Result<i32, Error> {
        let Some(text) = read_text(&caller, "log", ptr, len)? else { return Ok(E_ARG) };
        let s = caller.data_mut();
        s.roll_window();
        if s.logs_in_window >= LOGS_PER_SECOND {
            return Ok(E_RATE);
        }
        s.logs_in_window += 1;
        s.logger.info(format!("[script {}] {text}", s.name));
        Ok(0)
    })?;

    linker.func_wrap(M, "event_str", |mut caller: C<'_>, index: i32, ptr: i32, cap: i32| -> Result<i32, Error> {
        let Some(s) = usize::try_from(index).ok().and_then(|i| caller.data().strs.get(i)).cloned() else { return Ok(E_ARG) };
        write(&mut caller, "event_str", ptr, cap, s.as_bytes())
    })?;

    linker.func_wrap(M, "send_chat", |mut caller: C<'_>, to: i32, ptr: i32, len: i32| -> Result<i32, Error> {
        let Some(text) = read_text(&caller, "send_chat", ptr, len)? else { return Ok(E_ARG) };
        let s = caller.data_mut();
        let Some(to) = player_id(to).filter(|&id| s.world.player(id).is_some()) else { return Ok(E_PLAYER) };
        let g = s.gate(P_CHAT, "send_chat");
        if g == 0 {
            s.actions.push(Action::Tell { to, text });
        }
        Ok(g)
    })?;

    linker.func_wrap(M, "broadcast", |mut caller: C<'_>, ptr: i32, len: i32| -> Result<i32, Error> {
        let Some(text) = read_text(&caller, "broadcast", ptr, len)? else { return Ok(E_ARG) };
        let s = caller.data_mut();
        let g = s.gate(P_CHAT, "broadcast");
        if g == 0 {
            s.actions.push(Action::Broadcast { text });
        }
        Ok(g)
    })?;

    linker.func_wrap(M, "money_get", |caller: C<'_>, id: i32, bank: i32| -> i64 {
        let s = caller.data();
        if s.perms & P_ECONOMY == 0 {
            return i64::from(E_PERMISSION);
        }
        match player_id(id).and_then(|id| s.world.player(id)) {
            Some(p) => if bank != 0 { p.bank } else { p.cash },
            None => i64::from(E_PLAYER),
        }
    })?;

    for (call, sign) in [("money_give", 1i64), ("money_take", -1)] {
        linker.func_wrap(M, call, move |mut caller: C<'_>, id: i32, amount: i64, bank: i32| -> i32 {
            let s = caller.data_mut();
            if !(1..=MAX_AMOUNT).contains(&amount) {
                return E_ARG;
            }
            let Some(id) = player_id(id).filter(|&id| s.world.player(id).is_some()) else { return E_PLAYER };
            let bank = bank != 0;
            let have = s.world.player(id).map_or(0, |p| if bank { p.bank } else { p.cash });
            if sign < 0 && have < amount {
                return E_MONEY;
            }
            let g = s.gate(P_ECONOMY, call);
            if g != 0 {
                return g;
            }
            let delta = sign * amount;
            if let Some(p) = s.world.players.iter_mut().find(|p| p.id == id) {
                let v = if bank { &mut p.bank } else { &mut p.cash };
                *v = v.saturating_add(delta).clamp(0, MAX_AMOUNT);
            }
            s.logger.info(format!("[scripts] {} {} player {id} {amount} {}", s.name, if sign > 0 { "gave" } else { "took from" }, if bank { "bank" } else { "cash" }));
            s.actions.push(Action::Money { id, delta, bank });
            0
        })?;
    }

    linker.func_wrap(M, "teleport", |mut caller: C<'_>, id: i32, x: f32, y: f32, z: f32| -> i32 {
        let s = caller.data_mut();
        let pos = [x, y, z];
        if pos.iter().any(|v| !v.is_finite() || v.abs() > 100_000.0) {
            return E_ARG;
        }
        let Some(p) = player_id(id).and_then(|id| s.world.player(id)) else { return E_PLAYER };
        if !p.extras {
            return E_UNSUPPORTED;
        }
        let id = p.id;
        let g = s.gate(P_TELEPORT, "teleport");
        if g == 0 {
            s.logger.info(format!("[scripts] {} teleports player {id} to {x:.1}, {y:.1}, {z:.1}", s.name));
            s.actions.push(Action::Teleport { id, pos });
        }
        g
    })?;

    linker.func_wrap(M, "kick", |mut caller: C<'_>, id: i32, ptr: i32, len: i32| -> Result<i32, Error> {
        let Some(reason) = read_text(&caller, "kick", ptr, len)? else { return Ok(E_ARG) };
        let s = caller.data_mut();
        let Some(id) = player_id(id).filter(|&id| s.world.player(id).is_some()) else { return Ok(E_PLAYER) };
        let g = s.gate(P_KICK, "kick");
        if g == 0 {
            s.logger.info(format!("[scripts] {} kicks player {id}: {reason}", s.name));
            s.actions.push(Action::Kick { id, reason });
        }
        Ok(g)
    })?;

    linker.func_wrap(M, "player_count", |caller: C<'_>| -> i32 { caller.data().world.players.len() as i32 })?;

    linker.func_wrap(M, "player_id_at", |caller: C<'_>, index: i32| -> i32 {
        usize::try_from(index).ok().and_then(|i| caller.data().world.players.get(i)).map_or(E_PLAYER, |p| i32::from(p.id))
    })?;

    linker.func_wrap(M, "player_name", |mut caller: C<'_>, id: i32, ptr: i32, cap: i32| -> Result<i32, Error> {
        let Some(name) = player_id(id).and_then(|id| caller.data().world.player(id)).map(|p| p.name.clone()) else { return Ok(E_PLAYER) };
        write(&mut caller, "player_name", ptr, cap, name.as_bytes())
    })?;

    linker.func_wrap(M, "player_number", |caller: C<'_>, id: i32| -> i32 {
        player_id(id).and_then(|id| caller.data().world.player(id)).map_or(E_PLAYER, |p| i32::try_from(p.number).unwrap_or(i32::MAX))
    })?;

    linker.func_wrap(M, "player_pos", |mut caller: C<'_>, id: i32, ptr: i32| -> Result<i32, Error> {
        let Some(p) = player_id(id).and_then(|id| caller.data().world.player(id)) else { return Ok(E_PLAYER) };
        let Some(pos) = p.pos else { return Ok(E_MISSING) };
        let bytes: Vec<u8> = pos.iter().flat_map(|v| v.to_le_bytes()).collect();
        write(&mut caller, "player_pos", ptr, 12, &bytes).map(|_| 0)
    })?;

    linker.func_wrap(M, "timer_set", |mut caller: C<'_>, delay_ms: i32, tag: i32| -> i32 {
        let s = caller.data_mut();
        if s.perms & P_TIMERS == 0 {
            return s.gate(P_TIMERS, "timer_set");
        }
        let delay = Duration::from_millis(u64::from(delay_ms.max(0) as u32));
        if !(TIMER_MIN..=TIMER_MAX).contains(&delay) {
            return E_ARG;
        }
        if s.timers.len() >= MAX_TIMERS {
            return E_FULL;
        }
        s.timers.push((s.now + delay, tag));
        0
    })?;

    linker.func_wrap(M, "timer_cancel", |mut caller: C<'_>, tag: i32| -> i32 {
        let s = caller.data_mut();
        if s.perms & P_TIMERS == 0 {
            return s.gate(P_TIMERS, "timer_cancel");
        }
        let before = s.timers.len();
        s.timers.retain(|(_, t)| *t != tag);
        (before - s.timers.len()) as i32
    })?;

    linker.func_wrap(M, "kv_get", |mut caller: C<'_>, kptr: i32, klen: i32, ptr: i32, cap: i32| -> Result<i32, Error> {
        let Some(key) = read(&caller, "kv_get", kptr, klen, super::kv::MAX_KEY)? else { return Ok(E_ARG) };
        let Some(v) = caller.data().kv.get(&key).map(<[u8]>::to_vec) else { return Ok(E_MISSING) };
        write(&mut caller, "kv_get", ptr, cap, &v)
    })?;

    linker.func_wrap(M, "kv_set", |mut caller: C<'_>, kptr: i32, klen: i32, vptr: i32, vlen: i32| -> Result<i32, Error> {
        let Some(key) = read(&caller, "kv_set", kptr, klen, super::kv::MAX_KEY)? else { return Ok(E_ARG) };
        let Some(value) = read(&caller, "kv_set", vptr, vlen, super::kv::MAX_VALUE)? else { return Ok(E_ARG) };
        Ok(match caller.data_mut().kv.set(&key, &value) {
            Ok(()) => 0,
            Err(KvError::Size) => E_ARG,
            Err(KvError::Full) => E_FULL,
        })
    })?;

    linker.func_wrap(M, "kv_delete", |mut caller: C<'_>, kptr: i32, klen: i32| -> Result<i32, Error> {
        let Some(key) = read(&caller, "kv_delete", kptr, klen, super::kv::MAX_KEY)? else { return Ok(E_ARG) };
        Ok(if caller.data_mut().kv.delete(&key) { 0 } else { E_MISSING })
    })?;

    linker.func_wrap(M, "random", |mut caller: C<'_>, n: i32| -> i32 {
        if n <= 0 {
            return E_ARG;
        }
        (caller.data_mut().next_random() % n as u64) as i32
    })?;

    Ok(())
}

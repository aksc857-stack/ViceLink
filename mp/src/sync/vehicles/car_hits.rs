// SPDX-License-Identifier: GPL-3.0-or-later
//! Car hits (0.19.0): bullets hurt the owner's real car, not only its copy.
//!
//! A copy is bullet-open (the other proofs stay on, [`COPY_PROOF_MASK`]). Each frame its health is
//! compared with what its owner last sent; when it is lower and we did it
//! (`HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY` with our ped or our car), the loss is sent to the owner as
//! `EntityHit { vehicle: true }` (the server only passes it to the car's owner), and the copy is put
//! back to the owner's health at once, so it never burns out here first. The owner takes the loss
//! from its real car; the next state it sends carries the new health to every copy.

use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, ScriptHandle, get_script_handle};
use vicelink_game::natives::{self, Arg, rva};
use vicelink_game::rva::RvaTable;
use vicelink_game::vehicle::{read_car_parts_with_handle, set_car_parts_with_handle};
use vicelink_mp_proto::EventPayload;

use super::{CopyLifecycle, VehiclesModule};
use crate::logger::LogHandle;
use crate::net::OutboundSender;

/// Proof bits on a copy: everything but bullets (bit 0) and "damaged by nothing" (bit 4).
/// eDamageProofFlags: 0 bullets, 1 flames, 2 collisions, 3 melee, 4 nothing, 6 explosions.
pub const COPY_PROOF_MASK: i32 = 0xFF & !(1 << 0) & !(1 << 4);
/// Smallest loss worth sending (1 % of engine health).
const MIN_LOSS: f32 = 0.01;
/// Losses on one copy are added up and sent at most this often.
const SEND_EVERY: Duration = Duration::from_millis(200);

/// A copy's health loss since its owner's last state (`0` when none).
pub fn loss(owner_health: f32, local: [f32; 3]) -> f32 {
    let lowest = local[0].min(local[1]);
    if owner_health.is_finite() && lowest.is_finite() { (owner_health - lowest).max(0.0) } else { 0.0 }
}

/// What the owner's car keeps after a hit of `damage` (thousandths), never below 0.
pub fn after_hit(parts: [f32; 3], damage: u16) -> [f32; 3] {
    let d = f32::from(damage) / 1000.0;
    [(parts[0] - d).max(0.0), (parts[1] - d).max(0.0), parts[2]]
}

#[derive(Default)]
pub(super) struct CarHits {
    /// net id -> (loss not sent yet, last send).
    pending: std::collections::HashMap<u32, (f32, Option<Instant>)>,
    /// Hits on our own cars from the others, applied on the game thread.
    incoming: Vec<(u32, u16)>,
}

impl VehiclesModule {
    pub(super) fn queue_car_hit(&mut self, net_id: u32, damage: u16) {
        if self.car_hits.incoming.len() < 64 {
            self.car_hits.incoming.push((net_id, damage));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_car_hits_game(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, out: &OutboundSender, local_ped: u64, local_veh: u64, now: Instant, logger: Option<&LogHandle>) {
        // Owner: hits on our cars.
        for (net_id, damage) in std::mem::take(&mut self.car_hits.incoming) {
            let Some(entity) = self.local_entity_ids.iter().find(|(_, r)| r.net_id == net_id).map(|(&e, _)| e) else { continue };
            let Some(h) = get_script_handle(gt, base, rvas, entity) else { continue };
            if let Some(parts) = read_car_parts_with_handle(gt, base, rvas, h) {
                let next = after_hit(parts, damage);
                set_car_parts_with_handle(base, rvas, h, next);
                self.log_info(logger, format!("[car_hits] our car {net_id:#x} hit by another player: -{damage}, engine {:.0} -> {:.0}", parts[0] * 1000.0, next[0] * 1000.0));
            }
        }
        // Everyone: our hits on the copies.
        let me: Vec<ScriptHandle> = [local_ped, local_veh].into_iter().filter(|&e| e != 0).filter_map(|e| get_script_handle(gt, base, rvas, e)).collect();
        if me.is_empty() {
            return;
        }
        let key = |k: &str, f: u64| rvas.get(k).unwrap_or(f);
        let copies: Vec<(u32, u64, f32)> = self
            .remotes
            .iter()
            .filter_map(|(&id, rv)| {
                let CopyLifecycle::Live { entity, .. } = rv.lifecycle else { return None };
                let owner = f32::from(rv.buffer.latest()?.state.health) / 1000.0;
                (rv.proofed_entity == entity && entity != local_veh).then_some((id, entity, owner))
            })
            .collect();
        for (net_id, entity, owner) in copies {
            let Some(h) = get_script_handle(gt, base, rvas, entity) else { continue };
            let Some(parts) = read_car_parts_with_handle(gt, base, rvas, h) else { continue };
            let lost = loss(owner, parts);
            if lost >= MIN_LOSS {
                let ours = me.iter().any(|&m| {
                    natives::call(gt, base, key("native.has_entity_been_damaged_by_entity", rva::HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY), &[Arg::Handle(h), Arg::Handle(m), Arg::Bool(true), Arg::Bool(false)])
                        .is_some_and(natives::ret_bool)
                });
                let _ = natives::call(gt, base, key("native.clear_entity_last_damage_entity", rva::CLEAR_ENTITY_LAST_DAMAGE_ENTITY), &[Arg::Handle(h)]);
                // Back to the owner's health either way: only the owner's game decides.
                set_car_parts_with_handle(base, rvas, h, [owner, owner, parts[2].max(owner)]);
                if ours {
                    self.car_hits.pending.entry(net_id).or_default().0 += lost;
                }
            }
            if let Some((sum, last)) = self.car_hits.pending.get_mut(&net_id)
                && *sum >= MIN_LOSS
                && last.is_none_or(|t| now.saturating_duration_since(t) >= SEND_EVERY)
            {
                let damage = (*sum * 1000.0).round().clamp(1.0, 1000.0) as u16;
                if out.send_reliable_event(EventPayload::EntityHit { vehicle: true, net_id, damage, weapon_hash: 0 }) {
                    *sum = 0.0;
                    *last = Some(now);
                }
            }
        }
        self.car_hits.pending.retain(|id, _| self.remotes.contains_key(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loss_is_what_we_took_below_the_owner_and_hits_never_go_below_zero() {
        assert_eq!(loss(0.8, [0.8, 0.8, 1.0]), 0.0);
        assert!((loss(0.8, [0.75, 0.6, 1.0]) - 0.2).abs() < 1e-6, "the lower of engine and body");
        assert_eq!(loss(0.5, [0.9, 0.9, 1.0]), 0.0, "healthier than the owner: nothing");
        let h = after_hit([0.3, 0.5, 1.0], 400);
        assert!(h[0] == 0.0 && (h[1] - 0.1).abs() < 1e-6 && h[2] == 1.0, "{h:?}");
        assert_eq!(COPY_PROOF_MASK, 0xEE);
    }
}

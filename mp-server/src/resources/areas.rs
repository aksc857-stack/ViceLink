//! Logical areas for server scripts (0.24.0, the plan's C6.4), with SixM's API: `world.area`,
//! `world.inside`, `world.inspect`, `world.move`, `world.remove`, `world.watch("enter"/"exit")`.
//! Nothing is drawn. Membership comes only from the positions the server already has.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// SixM's limits per resource.
pub const MOST_AREAS: usize = 32;
pub const MOST_MEMBERS: usize = 512;
/// Checks at most five times a second.
pub const EVERY: Duration = Duration::from_millis(200);
/// A pose older than this is no proof of where the player is.
pub const STALE: Duration = Duration::from_secs(2);
/// Leaving needs this much past the radius, so standing on the edge does not flicker.
pub const EXIT_MARGIN: f32 = 0.5;

/// What the server knows of a player for areas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub pos: [f32; 3],
    pub dimension: u32,
    pub fresh: bool,
    pub alive: bool,
    pub on_foot: bool,
    pub driving: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    Zone(u32),
    /// Only this player, in the dimension they were in when it was made.
    Player(u16, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Walk,
    Drive,
    Any,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "walk" => Some(Mode::Walk),
            "drive" => Some(Mode::Drive),
            "any" => Some(Mode::Any),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Walk => "walk",
            Mode::Drive => "drive",
            Mode::Any => "any",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Area {
    pub scope: Scope,
    pub pos: [f32; 3],
    pub radius: f32,
    pub mode: Mode,
    pub rev: u32,
    pub inside: BTreeSet<u16>,
}

/// One change to tell the script: `(enter, handle, player, why)`.
pub type Transition = (bool, String, u16, &'static str);

/// A resource's areas.
#[derive(Default, Debug)]
pub struct Areas {
    pub list: BTreeMap<String, Area>,
    next: u32,
    last: Option<Instant>,
    /// Exits owed by `move`/`remove`, told at the next check.
    owed: Vec<Transition>,
}

impl Areas {
    /// A new area, or why not (SixM's words: invalid, limit).
    pub fn add(&mut self, scope: Scope, pos: [f32; 3], radius: f32, mode: Mode) -> Result<String, &'static str> {
        if !valid_pos(pos) || !(0.5..=100.0).contains(&radius) {
            return Err("invalid");
        }
        if self.list.len() >= MOST_AREAS {
            return Err("limit");
        }
        self.next += 1;
        let h = format!("area:{}", self.next);
        self.list.insert(h.clone(), Area { scope, pos, radius, mode, rev: 1, inside: BTreeSet::new() });
        Ok(h)
    }

    /// Moves an area: a new membership revision (everyone inside exits, and enters again if still inside).
    pub fn moved(&mut self, h: &str, pos: [f32; 3]) -> Result<(), &'static str> {
        if !valid_pos(pos) {
            return Err("invalid");
        }
        let a = self.list.get_mut(h).ok_or("missing")?;
        a.pos = pos;
        a.rev += 1;
        for id in std::mem::take(&mut a.inside) {
            self.owed.push((false, h.to_owned(), id, "outside_or_changed"));
        }
        Ok(())
    }

    pub fn remove(&mut self, h: &str) -> bool {
        let Some(a) = self.list.remove(h) else { return false };
        for id in a.inside {
            self.owed.push((false, h.to_owned(), id, "outside_or_changed"));
        }
        true
    }

    /// Checks every area against `players` (at most every [`EVERY`]): who entered, who left.
    pub fn sample(&mut self, players: &[(u16, Pose)], now: Instant) -> Vec<Transition> {
        let mut out = std::mem::take(&mut self.owed);
        if self.list.is_empty() || self.last.is_some_and(|t| now.saturating_duration_since(t) < EVERY) {
            return out;
        }
        self.last = Some(now);
        // A private area ends when its player leaves or changes dimension.
        let gone: Vec<String> = self
            .list
            .iter()
            .filter(|(_, a)| matches!(a.scope, Scope::Player(id, dim) if players.iter().find(|(p, _)| *p == id).is_none_or(|(_, q)| q.dimension != dim)))
            .map(|(h, _)| h.clone())
            .collect();
        for h in gone {
            if let Some(a) = self.list.remove(&h) {
                out.extend(a.inside.into_iter().map(|id| (false, h.clone(), id, "outside_or_changed")));
            }
        }
        let mut members: usize = self.list.values().map(|a| a.inside.len()).sum();
        for (h, a) in &mut self.list {
            // Players who left the server: the old view is cleaned up.
            let left: Vec<u16> = a.inside.iter().copied().filter(|id| !players.iter().any(|(p, _)| p == id)).collect();
            for id in left {
                a.inside.remove(&id);
                members -= 1;
                out.push((false, h.clone(), id, "view_invalidated"));
            }
            for &(id, p) in players {
                let in_scope = match a.scope {
                    Scope::All => true,
                    Scope::Zone(z) => p.dimension == z,
                    Scope::Player(only, dim) => only == id && p.dimension == dim,
                };
                let mode_ok = match a.mode {
                    Mode::Walk => p.on_foot,
                    Mode::Drive => p.driving,
                    Mode::Any => true,
                };
                let was = a.inside.contains(&id);
                let reach = if was { a.radius + EXIT_MARGIN } else { a.radius };
                let now_in = in_scope && p.fresh && p.alive && mode_ok && dist(p.pos, a.pos) <= reach;
                if now_in && !was && members < MOST_MEMBERS {
                    a.inside.insert(id);
                    members += 1;
                    out.push((true, h.clone(), id, ""));
                } else if !now_in && was {
                    a.inside.remove(&id);
                    members -= 1;
                    out.push((false, h.clone(), id, "outside_or_changed"));
                }
            }
        }
        out
    }
}

fn valid_pos(p: [f32; 3]) -> bool {
    p.iter().all(|v| v.is_finite() && v.abs() <= 100_000.0)
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(pos: [f32; 3]) -> Pose {
        Pose { pos, dimension: 0, fresh: true, alive: true, on_foot: true, driving: false }
    }

    #[test]
    fn enter_exit_margin_mode_death_scope_and_leaving() {
        let mut a = Areas::default();
        let t0 = Instant::now();
        let h = a.add(Scope::All, [0.0; 3], 5.0, Mode::Walk).unwrap();
        assert_eq!(a.add(Scope::All, [0.0; 3], 101.0, Mode::Any), Err("invalid"));
        assert_eq!(a.add(Scope::All, [f32::NAN, 0.0, 0.0], 5.0, Mode::Any), Err("invalid"));
        let mut t = t0;
        let mut step = |a: &mut Areas, ps: &[(u16, Pose)]| {
            t += EVERY;
            a.sample(ps, t)
        };
        assert_eq!(step(&mut a, &[(1, pose([4.0, 0.0, 0.0]))]), [(true, h.clone(), 1, "")]);
        assert!(step(&mut a, &[(1, pose([5.3, 0.0, 0.0]))]).is_empty(), "inside the exit margin: still in");
        assert_eq!(step(&mut a, &[(1, pose([5.6, 0.0, 0.0]))]), [(false, h.clone(), 1, "outside_or_changed")]);
        assert_eq!(step(&mut a, &[(1, pose([1.0, 0.0, 0.0]))]).len(), 1, "back in");
        assert_eq!(step(&mut a, &[(1, Pose { alive: false, ..pose([1.0, 0.0, 0.0]) })]).len(), 1, "dying exits");
        assert!(step(&mut a, &[(1, Pose { on_foot: false, driving: true, ..pose([1.0, 0.0, 0.0]) })]).is_empty(), "a walk area ignores drivers");
        assert!(step(&mut a, &[(1, Pose { fresh: false, ..pose([1.0, 0.0, 0.0]) })]).is_empty(), "a stale pose is no proof");
        assert_eq!(step(&mut a, &[(1, pose([1.0, 0.0, 0.0]))]).len(), 1);
        assert_eq!(step(&mut a, &[]), [(false, h.clone(), 1, "view_invalidated")], "left the server");
        // Moving: everyone inside exits; whoever is still inside enters again on the next check.
        assert_eq!(step(&mut a, &[(1, pose([1.0, 0.0, 0.0]))]).len(), 1);
        a.moved(&h, [1.5, 0.0, 0.0]).unwrap();
        let tr = step(&mut a, &[(1, pose([1.0, 0.0, 0.0]))]);
        assert_eq!(tr, [(false, h.clone(), 1, "outside_or_changed"), (true, h.clone(), 1, "")]);
        // A private area ends when its player changes dimension.
        let p = a.add(Scope::Player(2, 0), [0.0; 3], 5.0, Mode::Any).unwrap();
        step(&mut a, &[(2, pose([0.0; 3]))]);
        assert!(a.list.contains_key(&p));
        step(&mut a, &[(2, Pose { dimension: 7, ..pose([0.0; 3]) })]);
        assert!(!a.list.contains_key(&p), "gone with the dimension change");
        // Checks run at most every EVERY.
        let before = a.sample(&[(3, pose([0.0; 3]))], t);
        assert!(before.is_empty());
    }
}

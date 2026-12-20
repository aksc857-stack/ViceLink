//! Events added in 0.26.0, carried as [`EventPayload::Unknown`] tags well above the known ones.
//!
//! Servers relay unknown tags unchanged and older clients skip them, so nothing has to be gated
//! by version: a 0.25.x player simply does not see tyres, locks or jacks of newer players.

use crate::EventPayload;

/// Wire tags (kept far from [`crate::events::ev_tag::LAST_KNOWN`] so later known events never meet them).
pub mod tag {
    pub const TYRES: u8 = 0xC0;
    pub const LOCK: u8 = 0xC1;
    pub const JACK: u8 = 0xC2;
    pub const ACTIONS: u8 = 0xC3;
    /// Server to client only: this server passes the events above on (to 0.26.0+ players only).
    pub const SERVER_OK: u8 = 0xC4;
    /// Every tag of this module.
    pub const fn is_layer(tag: u8) -> bool {
        matches!(tag, TYRES..=SERVER_OK)
    }
}

/// Whether a client of `mp_version` reads these events (0.26.0 and later; same major).
pub fn version_reads_layer(mp_version: &str) -> bool {
    let mut it = mp_version.split('.').map(|p| p.parse::<u32>().ok());
    match (it.next().flatten(), it.next().flatten()) {
        (Some(0), Some(minor)) => minor >= 26,
        (Some(major), _) => major >= 1,
        _ => false,
    }
}

/// The server's "events are passed on" note.
pub fn server_ok() -> EventPayload {
    EventPayload::Unknown { tag: tag::SERVER_OK, data: Vec::new() }
}

/// Action kinds counted by [`LayerEvent::Actions`] (index into its counters).
pub mod action {
    pub const JUMP: usize = 0;
    pub const MELEE: usize = 1;
    pub const RELOAD: usize = 2;
    pub const ENTER: usize = 3;
    pub const EXIT: usize = 4;
    pub const SEAT: usize = 5;
    pub const COUNT: usize = 6;
    pub const NAMES: [&str; COUNT] = ["jump", "melee", "reload", "enter", "exit", "seat change"];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerEvent {
    /// The owner's car `net_id`: bit `i` set = tyre `i` burst (wheels 0..=5, then 45 and 47).
    Tyres { net_id: u32, burst: u8 },
    /// The owner's car `net_id`: the game's door lock status (`0`..=10).
    Lock { net_id: u32, status: u8 },
    /// The sender pulls whoever sits in `seat` of car `net_id` out of it.
    Jack { net_id: u32, seat: u8 },
    /// The sender's running action counters (wrapping), see [`action`].
    Actions { counts: [u8; action::COUNT] },
}

/// Highest lock status the game uses (`eVehicleLockState`).
pub const MAX_LOCK_STATUS: u8 = 10;

impl LayerEvent {
    pub fn to_payload(&self) -> EventPayload {
        let (tag, data) = match *self {
            Self::Tyres { net_id, burst } => (tag::TYRES, [&net_id.to_le_bytes()[..], &[burst]].concat()),
            Self::Lock { net_id, status } => (tag::LOCK, [&net_id.to_le_bytes()[..], &[status]].concat()),
            Self::Jack { net_id, seat } => (tag::JACK, [&net_id.to_le_bytes()[..], &[seat]].concat()),
            Self::Actions { counts } => (tag::ACTIONS, counts.to_vec()),
        };
        EventPayload::Unknown { tag, data }
    }

    /// `None` for any other event and for malformed data (never trusted beyond its size and ranges).
    pub fn from_payload(p: &EventPayload) -> Option<Self> {
        let EventPayload::Unknown { tag, data } = p else { return None };
        let id_and = |d: &[u8]| -> Option<(u32, u8)> {
            let b: [u8; 5] = d.try_into().ok()?;
            let id = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            (id != 0).then_some((id, b[4]))
        };
        Some(match *tag {
            tag::TYRES => {
                let (net_id, burst) = id_and(data)?;
                Self::Tyres { net_id, burst }
            }
            tag::LOCK => {
                let (net_id, status) = id_and(data)?;
                if status > MAX_LOCK_STATUS {
                    return None;
                }
                Self::Lock { net_id, status }
            }
            tag::JACK => {
                let (net_id, seat) = id_and(data)?;
                if seat > 15 {
                    return None;
                }
                Self::Jack { net_id, seat }
            }
            tag::ACTIONS => Self::Actions { counts: data.as_slice().try_into().ok()? },
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::ev_tag;

    #[test]
    fn layer_events_round_trip_through_the_unknown_payload() {
        for ev in [
            LayerEvent::Tyres { net_id: 0x2_0001, burst: 0b1000_0101 },
            LayerEvent::Lock { net_id: 7, status: 2 },
            LayerEvent::Jack { net_id: 9, seat: 0 },
            LayerEvent::Actions { counts: [1, 2, 3, 4, 5, 255] },
        ] {
            let p = ev.to_payload();
            let EventPayload::Unknown { tag, .. } = &p else { panic!() };
            assert!(*tag > ev_tag::LAST_KNOWN);
            assert_eq!(LayerEvent::from_payload(&p), Some(ev));
        }
    }

    #[test]
    fn only_newer_versions_read_layer_events() {
        assert!(version_reads_layer("0.26.0") && version_reads_layer("0.27.3") && version_reads_layer("1.0.0"));
        assert!(!version_reads_layer("0.25.1") && !version_reads_layer("") && !version_reads_layer("x"));
        assert!(tag::is_layer(tag::TYRES) && tag::is_layer(tag::SERVER_OK) && !tag::is_layer(0xC5));
    }

    #[test]
    fn bad_layer_data_is_dropped() {
        let bad = |tag, data: &[u8]| LayerEvent::from_payload(&EventPayload::Unknown { tag, data: data.to_vec() });
        assert_eq!(bad(tag::TYRES, &[1, 0, 0]), None);
        assert_eq!(bad(tag::TYRES, &[0, 0, 0, 0, 1]), None);
        assert_eq!(bad(tag::LOCK, &[1, 0, 0, 0, 11]), None);
        assert_eq!(bad(tag::JACK, &[1, 0, 0, 0, 16]), None);
        assert_eq!(bad(tag::ACTIONS, &[1, 2]), None);
        assert_eq!(bad(0xFE, &[]), None);
    }
}

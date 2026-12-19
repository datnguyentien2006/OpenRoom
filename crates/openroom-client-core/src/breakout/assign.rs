//! Pure assignment rules shared by the clients.
//!
//! The server is authoritative, but the Host's setup view previews an Auto
//! split before opening and the web/desktop clients need the same deterministic
//! answer. The host stays in Main by default so it can oversee and hop freely.

use std::collections::{BTreeMap, HashSet};

pub type ParticipantId = String;

/// Fewest rooms a breakout may open (mirrors `openroom_proto::breakout`).
pub const MIN_ROOMS: u8 = 2;
/// Most rooms a breakout may open.
pub const MAX_ROOMS: u8 = 10;

/// Why a manual assignment map was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssignError {
    /// The room count is outside `MIN_ROOMS..=MAX_ROOMS`.
    RoomCount(u8),
    /// An assignment names a room that does not exist.
    RoomIndex(u8),
    /// A participant was named that is not in the meeting.
    UnknownParticipant,
    /// The same participant appears twice in the list.
    DuplicateParticipant,
}

impl std::fmt::Display for AssignError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RoomCount(n) => write!(
                f,
                "a breakout needs {MIN_ROOMS}..={MAX_ROOMS} rooms, not {n}"
            ),
            Self::RoomIndex(i) => write!(f, "no breakout room {i}"),
            Self::UnknownParticipant => f.write_str("that participant is not in the meeting"),
            Self::DuplicateParticipant => f.write_str("a participant is assigned twice"),
        }
    }
}

impl std::error::Error for AssignError {}

fn clamp_rooms(room_count: u8) -> u8 {
    room_count.clamp(MIN_ROOMS, MAX_ROOMS)
}

/// Balanced round-robin across `1..=room_count`, leaving `host_id` in Main
/// (`0`). Deterministic for a given participant order.
pub fn assign_auto(
    participants: &[ParticipantId],
    room_count: u8,
    host_id: &ParticipantId,
) -> BTreeMap<ParticipantId, u8> {
    let count = clamp_rooms(room_count);
    let mut next = 1u8;
    let mut out = BTreeMap::new();
    for participant in participants {
        if out.contains_key(participant) {
            continue;
        }
        if participant == host_id {
            out.insert(participant.clone(), 0);
            continue;
        }
        out.insert(participant.clone(), next);
        next = if next >= count { 1 } else { next + 1 };
    }
    if !out.contains_key(host_id) {
        out.insert(host_id.clone(), 0);
    }
    out
}

/// Deterministic Fisher–Yates order from a 64-bit seed (SplitMix64), so two
/// clients given the same seed split the same meeting the same way without a
/// network round-trip.
pub fn shuffled_order(participants: &[ParticipantId], seed: u64) -> Vec<ParticipantId> {
    let mut order = participants.to_vec();
    let mut state = seed;
    let mut next = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    for i in (1..order.len()).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }
    order
}

/// [`assign_auto`] over a seeded shuffle of the participants.
pub fn assign_auto_seeded(
    participants: &[ParticipantId],
    room_count: u8,
    host_id: &ParticipantId,
    seed: u64,
) -> BTreeMap<ParticipantId, u8> {
    let order = shuffled_order(participants, seed);
    assign_auto(&order, room_count, host_id)
}

/// Validate a manual `(participant, room_index)` list against the meeting's
/// participants and room count, defaulting everyone unnamed to Main (`0`).
pub fn validate_manual(
    participants: &[ParticipantId],
    room_count: u8,
    manual: &[(ParticipantId, u8)],
) -> Result<BTreeMap<ParticipantId, u8>, AssignError> {
    if !(MIN_ROOMS..=MAX_ROOMS).contains(&room_count) {
        return Err(AssignError::RoomCount(room_count));
    }
    let known: HashSet<&str> = participants.iter().map(String::as_str).collect();
    let mut out: BTreeMap<ParticipantId, u8> =
        participants.iter().map(|p| (p.clone(), 0)).collect();
    let mut named: HashSet<&str> = HashSet::new();
    for (participant, index) in manual {
        if !known.contains(participant.as_str()) {
            return Err(AssignError::UnknownParticipant);
        }
        if *index > room_count {
            return Err(AssignError::RoomIndex(*index));
        }
        if !named.insert(participant.as_str()) {
            return Err(AssignError::DuplicateParticipant);
        }
        out.insert(participant.clone(), *index);
    }
    Ok(out)
}

/// Alias matching the wording used in the product spec.
pub fn manual_assignments(
    participants: &[ParticipantId],
    room_count: u8,
    manual: &[(ParticipantId, u8)],
) -> Result<BTreeMap<ParticipantId, u8>, AssignError> {
    validate_manual(participants, room_count, manual)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people(n: usize) -> Vec<ParticipantId> {
        (0..n).map(|i| format!("p{i:02}")).collect()
    }

    fn host() -> ParticipantId {
        "p00".to_string()
    }

    #[test]
    fn auto_is_balanced_and_keeps_the_host_in_main_for_every_size() {
        for n in 1..=50usize {
            for rooms in MIN_ROOMS..=MAX_ROOMS {
                let list = people(n);
                let map = assign_auto(&list, rooms, &host());
                assert_eq!(map.len(), n, "every participant is placed");
                assert_eq!(map[&host()], 0, "host stays in Main by default");
                assert!(map.values().all(|i| *i <= rooms));
                let mut counts = vec![0usize; usize::from(rooms) + 1];
                for idx in map.values() {
                    counts[usize::from(*idx)] += 1;
                }
                // Main holds only the host; the breakout rooms differ by at
                // most one person.
                for room in 1..usize::from(rooms) + 1 {
                    assert!(counts[room].abs_diff(counts[1]) <= 1, "n={n} rooms={rooms}");
                }
                let mut unique = HashSet::new();
                for p in &list {
                    assert!(unique.insert(p.clone()));
                }
            }
        }
    }

    #[test]
    fn seeded_shuffle_is_deterministic_and_a_permutation() {
        let list = people(20);
        let a = shuffled_order(&list, 42);
        let b = shuffled_order(&list, 42);
        let c = shuffled_order(&list, 43);
        assert_eq!(a, b);
        assert_ne!(a, c);
        let mut sorted = a.clone();
        sorted.sort();
        assert_eq!(sorted, list);
        assert_eq!(
            assign_auto_seeded(&list, 3, &host(), 7),
            assign_auto_seeded(&list, 3, &host(), 7)
        );
    }

    #[test]
    fn manual_keeps_unnamed_people_in_main_and_validates_targets() {
        let list = people(5);
        let manual = vec![("p01".to_string(), 1), ("p02".to_string(), 3)];
        let map = validate_manual(&list, 3, &manual).unwrap();
        assert_eq!(map["p01"], 1);
        assert_eq!(map["p02"], 3);
        assert_eq!(map["p03"], 0);
        assert_eq!(map["p00"], 0);

        assert_eq!(
            validate_manual(&list, 1, &[]),
            Err(AssignError::RoomCount(1))
        );
        assert_eq!(
            validate_manual(&list, 2, &[("p01".into(), 3)]),
            Err(AssignError::RoomIndex(3))
        );
        assert_eq!(
            validate_manual(&list, 2, &[("nobody".into(), 1)]),
            Err(AssignError::UnknownParticipant)
        );
        assert_eq!(
            validate_manual(&list, 2, &[("p01".into(), 1), ("p01".into(), 2)]),
            Err(AssignError::DuplicateParticipant)
        );
    }
}

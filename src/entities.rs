//! The world's entities as the host sees them, and the puppets a client draws
//! for them.
//!
//! There are no ids on the wire: an entity reference means nothing in another
//! game, and the pool hands a freed slot to whatever is created next.  So a
//! client matches every snapshot entry to the puppet nearest to it, of the
//! same model, which is what keeps a car bound to its puppet while it drives
//! instead of respawning a new one four times a second (see [`Tracker`]).

use serde::{Deserialize, Serialize};

/// A pedestrian.
pub const PED: u8 = 0;
/// A vehicle.
pub const VEHICLE: u8 = 1;

/// One entity of the host's world, as it goes on the wire.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// The model key, as `GET_ENTITY_MODEL` returns it.  Hex text on the wire:
    /// see [`crate::proto::u64hex`] for why a number would not do.
    #[serde(with = "crate::proto::u64hex")]
    pub m: u64,
    /// Its own origin: a ped's feet, a vehicle's ground contact.
    pub p: [f32; 3],
    /// Heading, radians.
    pub h: f32,
    /// [`PED`] or [`VEHICLE`].
    #[serde(default)]
    pub k: u8,
    /// The gun a ped has in hand (`GET_CURRENT_PED_WEAPON`); `0` for a vehicle,
    /// or for a ped with nothing in its hands.
    #[serde(default)]
    pub w: u32,
    /// Health, so a copy of the host's ped is hurt and dies where the host's
    /// does; `0` for a vehicle.
    #[serde(default)]
    pub hp: i32,
}

impl Seen {
    pub fn ped(m: u64, p: [f32; 3], h: f32) -> Seen {
        Seen { m, p, h, k: PED, w: 0, hp: 0 }
    }

    pub fn vehicle(m: u64, p: [f32; 3], h: f32) -> Seen {
        Seen { m, p, h, k: VEHICLE, w: 0, hp: 0 }
    }

    /// A ped that carries `w` and has `hp` health.
    pub fn armed(mut self, w: u32, hp: i32) -> Seen {
        self.w = w;
        self.hp = hp;
        self
    }

    /// The model the puppet needs in memory.
    pub fn model(&self) -> u64 {
        self.m
    }
}

/// How far a snapshot entry may be from the puppet it claims, in metres: no
/// entity travels further than this between two packets.
pub const MATCH_RANGE: f32 = 14.0;

/// How many packets an entity may be missing before its puppet is deleted.
pub const MISSES: u8 = 3;

/// A puppet currently drawn, and the last snapshot entry it was matched to.
#[derive(Debug, Clone, Copy)]
pub struct Slot {
    pub seen: Seen,
    pub missed: u8,
}

/// What the caller must do with its puppets after one snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Nothing is drawn for this slot yet: spawn it.
    Born(usize),
    /// It was seen again: move the puppet to it.
    Moved(usize),
    /// The host has not had it for [`MISSES`] packets: delete the puppet.
    Died(usize),
}

/// Matches snapshots to the puppets already drawn.  Slot indices are stable
/// for the life of a puppet, so the caller can keep its own entities in a map
/// keyed by them.
#[derive(Debug, Default)]
pub struct Tracker {
    slots: Vec<Option<Slot>>,
    // Scratch index, rebuilt from live slots before each snapshot. A bit
    // represents an unclaimed slot in a block of 64, not a network id.
    index: Vec<[u64; 64]>,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// What is drawn for one slot.
    pub fn slot(&self, at: usize) -> Option<Slot> {
        self.slots.get(at).copied().flatten()
    }

    /// How many puppets are live.
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Forgets everything, saying which slots the caller must delete.
    pub fn clear(&mut self) -> Vec<Change> {
        let mut changes = Vec::new();
        for at in 0..self.slots.len() {
            if self.slots[at].take().is_some() {
                changes.push(Change::Died(at));
            }
        }
        changes
    }

    /// One snapshot from the host: what to spawn, move and delete.
    pub fn step(&mut self, list: &[Seen]) -> Vec<Change> {
        let mut changes = Vec::with_capacity(list.len());
        self.index.clear();
        self.index.resize(self.slots.len().div_ceil(64), [0; 64]);
        for (i, entry) in self.slots.iter().enumerate() {
            if let Some(slot) = entry {
                self.index[i / 64][group(&slot.seen)] |= 1u64 << (i % 64);
            }
        }
        let mut free = 0;
        for want in list {
            let group = group(want);
            let mut best: Option<(usize, f32)> = None;
            // Keep the original lowest-slot tie break, including across blocks.
            for (block, keys) in self.index.iter().enumerate() {
                let mut bits = keys[group];
                while bits != 0 {
                    let i = block * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let old = &self.slots[i].as_ref().unwrap().seen;
                    if old.k != want.k || old.m != want.m {
                        continue;
                    }
                    let d = apart(old.p, want.p);
                    if d <= MATCH_RANGE && best.is_none_or(|(_, distance)| d < distance) {
                        best = Some((i, d));
                    }
                }
            }
            match best {
                Some((at, _)) => {
                    self.index[at / 64][group] &= !(1u64 << (at % 64));
                    if let Some(slot) = self.slots[at].as_mut() {
                        slot.seen = *want;
                        slot.missed = 0;
                    }
                    changes.push(Change::Moved(at));
                }
                None => {
                    // New slots never enter this snapshot's index, even if a
                    // hole is reused. Two new peds cannot claim the same id.
                    while free < self.slots.len() && self.slots[free].is_some() {
                        free += 1;
                    }
                    if free == self.slots.len() {
                        self.slots.push(None);
                    }
                    let at = free;
                    free += 1;
                    self.slots[at] = Some(Slot { seen: *want, missed: 0 });
                    changes.push(Change::Born(at));
                }
            }
        }
        for at in 0..self.slots.len() {
            let Some(slot) = self.slots[at].as_mut() else { continue };
            if self.index.get(at / 64).is_none_or(|keys| {
                keys[group(&slot.seen)] & (1u64 << (at % 64)) == 0
            }) {
                continue;
            }
            slot.missed += 1;
            if slot.missed >= MISSES {
                self.slots[at] = None;
                changes.push(Change::Died(at));
            }
        }
        changes
    }

}

// Model keys can carry significant bits in either half. Always compare
// the full kind and key before using a candidate.
fn group(seen: &Seen) -> usize {
    ((seen.m ^ (seen.m >> 32) ^ u64::from(seen.k)) & 63) as usize
}

/// How far apart two positions are, in metres.
fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn births_in_reused_slots_are_not_matched_again_or_aged() {
        let mut t = Tracker::new();
        let ped = Seen::ped(1, [0.; 3], 0.);
        let car = Seen::vehicle(64, [0.; 3], 0.);
        t.step(&[ped, car]);
        for _ in 0..MISSES {
            t.step(&[car]);
        }
        assert_eq!(t.step(&[ped, ped, car]), [Change::Born(0), Change::Born(2), Change::Moved(1)]);
        assert_eq!(t.slot(0).unwrap().missed, 0);
        assert_eq!(t.step(&[ped, ped]), [Change::Moved(0), Change::Moved(2)]);
    }

    #[test]
    fn collisions_across_blocks_preserve_kind_and_lowest_index() {
        let mut t = Tracker::new();
        let mut list: Vec<_> = (0..129).map(|i| Seen::ped(i * 64, [0.; 3], 0.)).collect();
        list[128] = list[64];
        t.step(&list);
        list.reverse();
        let changes = t.step(&list);
        assert_eq!(changes[0], Change::Moved(64));
        assert_eq!(changes[64], Change::Moved(128));
        assert_eq!(changes[128], Change::Moved(0));
        assert_eq!(t.clear().len(), 129);
        assert_eq!(t.step(&list)[0], Change::Born(0));
    }

    #[test]
    fn a_world_model_key_crosses_the_relay_as_text() {
        let car = Seen::vehicle(0xAB82_B7E1_69E2_2800, [1.0, 2.0, 3.0], 0.5);
        let text = serde_json::to_string(&car).unwrap();
        assert!(text.contains("\"m\":\"AB82B7E169E22800\""), "{text}");
        let back: Seen = serde_json::from_str(&text).unwrap();
        assert_eq!(back, car);
    }

    const CAR: u64 = 0xCA_0001;
    const OTHER_CAR: u64 = 0xCA_0002;
    const MAN: u64 = 0xAA_0001;

    #[test]
    fn a_car_keeps_its_puppet_while_it_drives() {
        let mut t = Tracker::new();
        assert_eq!(t.step(&[Seen::vehicle(CAR, [0.0, 0.0, 0.0], 0.0)]), vec![Change::Born(0)]);
        // A packet later it has moved three metres: the same puppet follows it.
        assert_eq!(t.step(&[Seen::vehicle(CAR, [3.0, 0.0, 0.0], 0.2)]), vec![Change::Moved(0)]);
        assert_eq!(t.len(), 1);
        assert_eq!(t.slot(0).unwrap().seen.p, [3.0, 0.0, 0.0]);
    }

    #[test]
    fn two_cars_are_two_puppets_and_the_nearer_one_wins() {
        let mut t = Tracker::new();
        let born = t.step(&[
            Seen::vehicle(CAR, [0.0, 0.0, 0.0], 0.0),
            Seen::vehicle(CAR, [40.0, 0.0, 0.0], 0.0),
        ]);
        assert_eq!(born, vec![Change::Born(0), Change::Born(1)]);
        // Swapped in the packet, still matched by where they are.
        let moved = t.step(&[
            Seen::vehicle(CAR, [40.5, 0.0, 0.0], 0.0),
            Seen::vehicle(CAR, [0.5, 0.0, 0.0], 0.0),
        ]);
        assert_eq!(moved, vec![Change::Moved(1), Change::Moved(0)]);
        assert_eq!(t.slot(0).unwrap().seen.p, [0.5, 0.0, 0.0]);
    }

    #[test]
    fn a_new_model_is_a_new_puppet() {
        let mut t = Tracker::new();
        t.step(&[Seen::vehicle(CAR, [0.0, 0.0, 0.0], 0.0)]);
        assert_eq!(t.step(&[Seen::vehicle(OTHER_CAR, [0.0, 0.0, 0.0], 0.0)]), vec![Change::Born(1)]);
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn a_ped_and_a_car_never_share_a_puppet() {
        let mut t = Tracker::new();
        t.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]);
        assert_eq!(t.step(&[Seen::vehicle(MAN, [0.0, 0.0, 0.0], 0.0)]), vec![Change::Born(1)]);
    }

    #[test]
    fn a_teleport_past_the_match_range_is_a_new_entity() {
        let mut t = Tracker::new();
        t.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]);
        assert_eq!(
            t.step(&[Seen::ped(MAN, [MATCH_RANGE + 1.0, 0.0, 0.0], 0.0)]),
            vec![Change::Born(1)]
        );
    }

    #[test]
    fn an_entity_the_host_lost_is_deleted_after_three_packets() {
        let mut t = Tracker::new();
        t.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]);
        assert!(t.step(&[]).is_empty()); // one miss: still drawn
        assert!(t.step(&[]).is_empty()); // two
        assert_eq!(t.step(&[]), vec![Change::Died(0)]); // three: gone
        assert!(t.is_empty());
    }

    #[test]
    fn a_slot_is_reused_and_clearing_says_what_to_delete() {
        let mut t = Tracker::new();
        t.step(&[Seen::ped(MAN, [0.0, 0.0, 0.0], 0.0)]);
        t.step(&[]);
        t.step(&[]);
        t.step(&[]); // slot 0 freed
        assert_eq!(t.step(&[Seen::vehicle(CAR, [9.0, 0.0, 0.0], 0.0)]), vec![Change::Born(0)]);
        assert_eq!(t.clear(), vec![Change::Died(0)]);
        assert!(t.is_empty());
    }

    #[test]
    fn a_snapshot_entry_survives_the_round_trip() {
        let seen = Seen::vehicle(CAR, [1.5, -2.0, 3.25], 0.75);
        let text = serde_json::to_string(&seen).unwrap();
        let back: Seen = serde_json::from_str(&text).unwrap();
        assert_eq!(back, seen);
        assert_eq!(back.k, VEHICLE);
    }

    #[test]
    fn a_ped_carries_its_gun_and_its_health() {
        let seen = Seen::ped(MAN, [0.0; 3], 0.0).armed(0x5875_B5DC, 120);
        let back: Seen = serde_json::from_str(&serde_json::to_string(&seen).unwrap()).unwrap();
        assert_eq!(back.w, 0x5875_B5DC);
        assert_eq!(back.hp, 120);
        // An armed ped is still the same model and kind on the wire.
        assert_eq!(back.m, MAN);
        assert_eq!(back.k, PED);
        assert_eq!(Seen::vehicle(CAR, [0.0; 3], 0.0).w, 0);
    }
}

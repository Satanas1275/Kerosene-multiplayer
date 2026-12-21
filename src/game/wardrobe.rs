//! All MetaPed calls run on the script fiber. Only local game handles go to the
//! adapter. Model replication stays active if this build lacks wardrobe support.
use super::{Duration, Entity, Hook, Instant, call, cell, create, id, log_line};
use crate::appearance::{Appearance, LIMIT, Outfit};

unsafe extern "C" {
    fn km_worn(base: u64, a: u64, b: u64, items: *mut u64, removable: *mut u32, cap: i32) -> i32;
    fn km_prepare(a: u64, b: u64, piece: u64, lo: *mut u64, hi: *mut u32) -> i32;
}

const WEAR: u64 = 0x33E80177B03DA5B6;
const REMOVE: u64 = 0xD91AA37E72B91618;

pub(super) struct Wardrobe {
    base: u64,
    next: Instant,
    owner: Option<(Instant, Entity)>,
    look: Option<Appearance>,
}

impl Wardrobe {
    pub(super) unsafe fn new(hook: &Hook, now: Instant) -> Self {
        let supported = hook
            .native_exists
            .is_some_and(|check| unsafe { check(WEAR) != 0 && check(REMOVE) != 0 });
        if !supported {
            log_line(
                hook,
                "Clothing natives unavailable. Syncing character models only.",
            );
        }
        Self {
            base: if supported {
                unsafe { create::game_base() }
            } else {
                0
            },
            next: now,
            owner: None,
            look: None,
        }
    }

    pub(super) unsafe fn read(
        &mut self,
        hook: &Hook,
        ped: Entity,
    ) -> Option<(Outfit, [u32; LIMIT])> {
        if self.base == 0 {
            return None;
        }
        let mut out = Outfit::default();
        let mut removable = [0; LIMIT];
        let n = unsafe {
            km_worn(
                self.base,
                ped.a,
                ped.b,
                out.0.as_mut_ptr(),
                removable.as_mut_ptr(),
                LIMIT as i32,
            )
        };
        if n == -2 {
            self.base = 0;
            log_line(
                hook,
                "MetaPed unavailable for this build or disabled after a fault. Syncing character models only.",
            );
        }
        (n >= 0).then_some((out, removable))
    }

    /// Only a joined lobby consumes the local appearance. A new lobby or
    /// character needs a fresh sample even inside the old 500 ms window.
    fn capture_due(&mut self, joined: Option<Instant>, ped: Entity, now: Instant) -> bool {
        let owner = joined.filter(|_| ped.valid()).map(|since| (since, ped));
        if self.owner != owner {
            self.owner = owner;
            self.look = None;
            self.next = now;
        }
        if owner.is_none() || now < self.next {
            return false;
        }
        self.next = now + Duration::from_millis(500);
        true
    }

    pub(super) unsafe fn capture(
        &mut self,
        hook: &Hook,
        joined: Option<Instant>,
        ped: Entity,
        now: Instant,
    ) -> Option<Appearance> {
        if self.capture_due(joined, ped, now) {
            let model = unsafe { cell(hook, id::GET_ENTITY_MODEL, &ped.cells()) };
            if model != 0 {
                let previous = self.look.filter(|l| l.model == model);
                let outfit = unsafe { self.read(hook, ped) }
                    .map(|(out, _)| out)
                    .or_else(|| previous.and_then(|l| l.outfit));
                self.look = Some(Appearance { model, outfit });
            }
        }
        self.look
    }

    pub(super) unsafe fn dress(
        &mut self,
        hook: &Hook,
        ped: Entity,
        want: Outfit,
        cursor: &mut usize,
    ) -> bool {
        let Some((current, removable)) = (unsafe { self.read(hook, ped) }) else {
            return false;
        };
        let [a, b] = ped.cells();
        let mut pending = false;
        let mut unavailable = false;
        let mut tried = 0;
        for piece in want.missing_batch(&current, cursor) {
            tried += 1;
            let (mut lo, mut hi) = (0, 0);
            match unsafe { km_prepare(a, b, piece, &mut lo, &mut hi) } {
                1 => {
                    unsafe { call(hook, WEAR, &[a, b, lo, hi as u64, 1]) };
                    pending = true;
                }
                0 => {
                    pending = true;
                }
                _ => unavailable = true,
            }
        }
        // Verify the new clothes on the next pass before taking old ones off.
        // Never remove an item based solely on a hash supplied by a peer.
        if pending || tried < want.pieces().filter(|p| !current.includes(*p)).count() {
            return false;
        }
        let mut changed = false;
        for (i, piece) in current.pieces().enumerate() {
            if !want.pieces().any(|p| p as u32 == piece as u32)
                && (removable[i] == 1 || (removable[i] == 2 && !unavailable))
            {
                unsafe { call(hook, REMOVE, &[a, b, piece as u32 as u64]) };
                changed = true;
            }
        }
        !changed
    }
}

// Keep the upstream notice with the standalone ASI as well as in the source.
#[used]
#[unsafe(link_section = ".rdata")]
static KEROSENE_NOTICE: [u8; include_bytes!("../../native/LICENSE-Kerosene").len()] =
    *include_bytes!("../../native/LICENSE-Kerosene");

#[cfg(test)]
mod tests {
    use super::*;

    fn empty(now: Instant) -> Wardrobe {
        Wardrobe { base: 0, next: now, owner: None, look: None }
    }

    #[test]
    fn no_idle_polls_then_immediate_capture_and_normal_cadence() {
        let t = Instant::now();
        let mut w = empty(t);
        let ped = Entity { a: 1, b: 2 };
        for ms in [0, 500, 1000, 5000] {
            assert!(!w.capture_due(None, ped, t + Duration::from_millis(ms)));
        }
        let join = t + Duration::from_secs(6);
        assert!(w.capture_due(Some(join), ped, join));
        assert!(!w.capture_due(Some(join), ped, join + Duration::from_millis(499)));
        assert!(w.capture_due(Some(join), ped, join + Duration::from_millis(500)));
        w.look = Some(Appearance::default());
        assert!(!w.capture_due(None, ped, join + Duration::from_millis(501)));
        assert!(w.look.is_none());
    }

    #[test]
    fn rapid_rejoin_and_ped_replacement_cannot_reuse_a_stale_outfit() {
        let t = Instant::now();
        let mut w = empty(t);
        let ped = Entity { a: 1, b: 2 };
        let other = Entity { a: 3, b: 4 };
        assert!(w.capture_due(Some(t), ped, t));
        w.look = Some(Appearance::default());
        let rejoin = t + Duration::from_millis(10);
        assert!(w.capture_due(Some(rejoin), ped, rejoin));
        assert!(w.look.is_none());
        w.look = Some(Appearance::default());
        assert!(w.capture_due(Some(rejoin), other, rejoin));
        assert!(w.look.is_none());
        w.look = Some(Appearance::default());
        assert!(!w.capture_due(Some(rejoin), Entity::default(), rejoin));
        assert!(w.look.is_none());
        assert!(w.capture_due(Some(rejoin), other, rejoin));
        assert_eq!(w.base, 0); // Do not re-enable a fault-disabled adapter.
    }
}

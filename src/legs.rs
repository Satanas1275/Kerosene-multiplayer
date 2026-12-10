//! A remote player's legs.
//!
//! [`Pacer`] reads how fast a peer is going off its packets and says which of
//! the engine's three gaits that is.  The legs test ([`tour`], [`Anchor`]) is a
//! double of our own that walks, runs and sprints in front of the player with
//! no lobby at all, so every way of giving a double legs can be looked at in
//! one game, by one player.
//!
//! This is the arithmetic alone, so it is tested on the host: the game half
//! (`game.rs`) hands the results to the engine.

use std::time::{Duration, Instant};

/// Which of the engine's three gaits a double is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    Walk,
    Run,
    Sprint,
}

impl Pace {
    /// The move-blend ratio a walk task is given for it.
    pub fn blend(self) -> f32 {
        match self {
            Pace::Walk => 1.0,
            Pace::Run => 2.0,
            Pace::Sprint => 3.0,
        }
    }
}

/// How long a speed is averaged over, in seconds.  One packet's speed is not a
/// speed: the script fiber and the relay both deliver packets unevenly, and a
/// gait picked from each one flickers between a walk and a run.
const SMOOTH: f32 = 0.30;
/// A packet that moved less than this did not move.
const STILL_STEP: f32 = 0.01;
/// A peer that has not moved for this long has stopped.  Longer than one
/// packet: a sender whose game runs slower than its packet rate repeats a
/// position while it walks.
const STILL_FOR: Duration = Duration::from_millis(110);
/// Further than this in one packet is a teleport, not a stride.
const JUMP: f32 = 8.0;
/// No packet for this long: the peer is gone or frozen, and its double stands.
const SILENCE: Duration = Duration::from_millis(600);
/// The speeds a gait is entered and left at, in metres per second.  Each pair
/// is apart, so a peer going at the edge of one does not change gait with
/// every packet.
const START: f32 = 0.6;
const STOP: f32 = 0.3;
const RUN_UP: f32 = 2.9;
const RUN_DOWN: f32 = 2.3;
const SPRINT_UP: f32 = 6.2;
const SPRINT_DOWN: f32 = 5.4;
/// A peer setting off is on a walk first, whatever its first packet measured.
const FIRST: f32 = 1.5;

/// How fast a peer is going, and on which gait, read off its packets.
#[derive(Debug, Clone, Copy)]
pub struct Pacer {
    /// The newest packet: where, and when it landed.
    last: Option<([f32; 3], Instant)>,
    /// When a packet last moved.
    moved: Option<Instant>,
    /// Metres per second, averaged over [`SMOOTH`].
    speed: f32,
    pace: Option<Pace>,
}

impl Default for Pacer {
    fn default() -> Pacer {
        Pacer::new()
    }
}

impl Pacer {
    pub fn new() -> Pacer {
        Pacer { last: None, moved: None, speed: 0.0, pace: None }
    }

    /// A packet landed at `at`, whether or not it moved the peer.
    pub fn heard(&mut self, p: [f32; 3], at: Instant) {
        let Some((was, then)) = self.last else {
            self.last = Some((p, at));
            return;
        };
        if at <= then {
            return;
        }
        self.last = Some((p, at));
        let dt = at.duration_since(then).as_secs_f32();
        let d = ((p[0] - was[0]).powi(2) + (p[1] - was[1]).powi(2) + (p[2] - was[2]).powi(2)).sqrt();
        if d > JUMP || dt > 1.0 {
            // A teleport, or the first packet after a silence: nothing to read
            // a gait from.
            self.stand();
            return;
        }
        if d < STILL_STEP {
            if self.moved.is_none_or(|moved| at.duration_since(moved) >= STILL_FOR) {
                self.stand();
                return;
            }
        } else {
            self.moved = Some(at);
        }
        if d >= STILL_STEP && self.pace.is_none() {
            self.speed = self.speed.max((d / dt.max(0.02)).min(FIRST));
        } else {
            // The average of `d / dt` over `dt`, folded into the one kept:
            // what a packet adds is its distance, however late or early it
            // landed, so a packet that arrives on the heels of a late one
            // gives back exactly what the late one seemed to lose.
            let kept = (-dt / SMOOTH).exp();
            self.speed = self.speed * kept + d * (1.0 - kept) / dt.max(1.0e-4);
        }
        // Only a packet that moved changes the gait: the ones that repeat a
        // place lower the average while a stop is being confirmed, and a
        // sprinter who stops must not be put on a run for those few packets.
        if d >= STILL_STEP {
            self.pace = step(self.pace, self.speed);
        }
    }

    fn stand(&mut self) {
        self.speed = 0.0;
        self.pace = None;
        self.moved = None;
    }

    /// The gait the peer is on at `now`; `None` while it stands.
    pub fn pace(&self, now: Instant) -> Option<Pace> {
        let (_, at) = self.last?;
        if now.saturating_duration_since(at) > SILENCE {
            return None;
        }
        self.pace
    }

    /// The averaged speed, in metres per second.
    pub fn speed(&self) -> f32 {
        self.speed
    }
}

/// One gait up or down from `pace`, or the same, for `speed`.
fn step(pace: Option<Pace>, speed: f32) -> Option<Pace> {
    match pace {
        None if speed >= START => Some(Pace::Walk),
        None => None,
        Some(Pace::Walk) if speed < STOP => None,
        Some(Pace::Walk) if speed > RUN_UP => Some(Pace::Run),
        Some(Pace::Run) if speed < RUN_DOWN => Some(Pace::Walk),
        Some(Pace::Run) if speed > SPRINT_UP => Some(Pace::Sprint),
        Some(Pace::Sprint) if speed < SPRINT_DOWN => Some(Pace::Run),
        same => same,
    }
}

// ---- The legs test ----------------------------------------------------------

/// The ways a double may be given legs (`gait=` in the settings), in the order
/// the legs test shows them: the walk order with the street walk's last cell,
/// the street walk's own cells, the cells of the first patches (to compare),
/// then the carried double.
pub const TOUR: [u8; 4] = [1, 6, 7, 0];
/// The same, followed by the two ways that force the ped's locomotion state:
/// a native nothing has called in game yet, so they are asked for by name
/// (`legs_test=2`) and come last.
pub const LONG_TOUR: [u8; 8] = [1, 6, 7, 0, 4, 5, 2, 3];
/// How long the test stays on one way, in seconds: one lap of the line.
pub const LAP: f32 = 24.0;
/// The line the test double goes up and down, in metres, and how far in front
/// of the player it is laid.
pub const LINE: f32 = 16.0;
pub const AHEAD: f32 = 5.0;
/// How much further away the second line is: its double is made of another
/// model and goes the other way, so the two pass each other in the middle.
pub const FAR: f32 = 2.5;
/// The test double's packets per second: the mod's own default rate, so the
/// double is drawn from what a real peer's packets would have been.
pub const PACKETS: f32 = 20.0;
/// What the test double does in a lap: a rest, then the line at each speed.
const REST: f32 = 1.5;
const SPEEDS: [f32; 3] = [1.4, 4.2, 7.0];

/// What `gait=` asks for, in a few words, for the screen and the log.
pub fn way_name(mode: u8) -> &'static str {
    match mode {
        0 => "no legs, the old slide (to compare)",
        1 => "walk order (setting A), held on its path",
        2 => "walk order + forced leg motion",
        3 => "forced leg motion only",
        4 => "walk order (setting A), left on its own legs",
        5 => "walk order (setting A), held on its path, no push",
        6 => "walk order (setting B: the street walk's own), held on its path",
        7 => "walk order (setting C: the first patches'), held on its path",
        _ => "unknown",
    }
}

/// Where the legs test is, `elapsed` seconds after it began.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    /// How many laps are behind it.
    pub lap: u32,
    /// Which of the tour's ways it is on, out of how many, and that way.
    pub way: usize,
    pub of: usize,
    pub mode: u8,
    /// Seconds into this lap, and seconds left of it.
    pub t: f32,
    pub left: f32,
}

/// The ways `legs_test` goes through: the short tour, or the long one for `2`.
pub fn ways(legs_test: u8) -> &'static [u8] {
    if legs_test >= 2 { &LONG_TOUR } else { &TOUR }
}

pub fn tour(elapsed: f32, ways: &[u8]) -> Step {
    let elapsed = elapsed.max(0.0);
    let lap = (elapsed / LAP).floor();
    let t = elapsed - lap * LAP;
    let lap = lap as u32;
    let of = ways.len().max(1);
    let way = lap as usize % of;
    Step { lap, way, of, mode: ways.get(way).copied().unwrap_or(0), t, left: LAP - t }
}

/// How far along the line (0 to [`LINE`] metres from its first end) the test
/// double is `t` seconds into lap `lap`, and which way it faces: `1.0` towards
/// the far end, `-1.0` back.  A lap walks the line, runs it back, sprints it
/// again, so it ends at the other end: every second lap is the mirror image.
pub fn along(lap: u32, t: f32) -> (f32, f32) {
    // When the next leg starts, where the double stands until then and which
    // way it faces there, and the way that leg goes.
    let mut at = REST;
    let mut s = 0.0;
    let mut facing = 1.0;
    let mut sign = 1.0;
    for speed in SPEEDS {
        if t < at {
            break;
        }
        let took = LINE / speed;
        if t < at + took {
            return mirrored(lap, s + sign * (t - at) * speed, sign);
        }
        s += sign * LINE;
        facing = sign;
        at += took + REST;
        sign = -sign;
    }
    mirrored(lap, s, facing)
}

fn mirrored(lap: u32, s: f32, sign: f32) -> (f32, f32) {
    if lap.is_multiple_of(2) { (s, sign) } else { (LINE - s, -sign) }
}

/// The heading that looks along (`dx`, `dy`), in the game's own unit: radians,
/// `0` looking along +Y and growing anticlockwise, so a heading of `h` looks
/// along `(-sin h, cos h)` (Kerosene's `headingTo`).
pub fn heading_along(dx: f32, dy: f32) -> f32 {
    (-dx).atan2(dy).rem_euclid(std::f32::consts::TAU)
}

/// The line the test double goes up and down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// The line's first end.
    origin: [f32; 3],
    /// The unit vector from it to the far end.
    dir: [f32; 2],
}

impl Anchor {
    /// A line across the view of a player standing at `p` and facing `h`:
    /// [`AHEAD`] metres in front, half to the left and half to the right, at
    /// the height of the player's own feet (so on flat ground).
    pub fn facing(p: [f32; 3], h: f32) -> Anchor {
        Anchor::facing_at(p, h, AHEAD)
    }

    /// The same line `ahead` metres in front instead.
    pub fn facing_at(p: [f32; 3], h: f32, ahead: f32) -> Anchor {
        let forward = [-h.sin(), h.cos()];
        let right = [h.cos(), h.sin()];
        let centre = [p[0] + forward[0] * ahead, p[1] + forward[1] * ahead];
        Anchor {
            origin: [
                centre[0] - right[0] * LINE * 0.5,
                centre[1] - right[1] * LINE * 0.5,
                p[2],
            ],
            dir: right,
        }
    }

    /// The middle of the line.
    pub fn centre(&self) -> [f32; 3] {
        self.pose(LINE * 0.5, 1.0).0
    }

    /// The position `s` metres along the line, and the heading of a double
    /// going `sign` along it.
    pub fn pose(&self, s: f32, sign: f32) -> ([f32; 3], f32) {
        (
            [
                self.origin[0] + self.dir[0] * s,
                self.origin[1] + self.dir[1] * s,
                self.origin[2],
            ],
            heading_along(self.dir[0] * sign, self.dir[1] * sign),
        )
    }

    /// The test double's newest packet `elapsed` seconds into the test: where
    /// it is, which way it faces, and how many seconds into the test that
    /// packet was sent.
    pub fn packet(&self, elapsed: f32) -> ([f32; 3], f32, f32) {
        self.packet_on(elapsed, false)
    }

    /// [`Anchor::packet`] for a double that starts at the other end
    /// (`mirror`): it goes the other way, leg for leg.
    pub fn packet_on(&self, elapsed: f32, mirror: bool) -> ([f32; 3], f32, f32) {
        let stamp = (elapsed.max(0.0) * PACKETS).floor() / PACKETS;
        let lap = (stamp / LAP).floor();
        let (s, sign) = along(lap as u32 + u32::from(mirror), stamp - lap * LAP);
        let (p, h) = self.pose(s, sign);
        (p, h, stamp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A peer going at `speed` along +X and sending twenty packets a second,
    /// each landing `late[i]` seconds after it was sent (cycled), for
    /// `seconds`: the pace after every packet.
    fn paces(speed: f32, late: &[f32], seconds: f32) -> Vec<Option<Pace>> {
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut out = Vec::new();
        let mut i = 0usize;
        loop {
            let sent = i as f32 * 0.05;
            if sent >= seconds {
                break;
            }
            let at = start + Duration::from_secs_f32(sent + late[i % late.len()]);
            pacer.heard([speed * sent, 0.0, 0.0], at);
            out.push(pacer.pace(at));
            i += 1;
        }
        out
    }

    #[test]
    fn a_steady_peer_is_on_one_gait() {
        for (speed, pace) in [(1.4, Pace::Walk), (4.2, Pace::Run), (7.0, Pace::Sprint)] {
            let seen = paces(speed, &[0.0], 4.0);
            // It is walking by its second packet, and on its gait within a second.
            assert_eq!(seen[1], Some(Pace::Walk), "{speed} m/s sets off on a walk");
            assert!(seen[20..].iter().all(|p| *p == Some(pace)), "{speed} m/s is {pace:?}: {:?}", &seen[20..24]);
        }
    }

    #[test]
    fn uneven_packets_do_not_change_the_gait() {
        // Packets sent evenly and delivered in bunches: every other one late,
        // one in four very late, two in three nearly on top of the next.
        for late in [&[0.0, 0.03][..], &[0.0, 0.0, 0.0, 0.045][..], &[0.04, 0.04, 0.0][..]] {
            for (speed, pace) in [(1.4, Pace::Walk), (4.2, Pace::Run), (7.0, Pace::Sprint)] {
                let seen = paces(speed, late, 6.0);
                let settled = &seen[seen.len() / 3..];
                assert!(
                    settled.iter().all(|p| *p == Some(pace)),
                    "{speed} m/s with packets {late:?} late stays {pace:?}: {settled:?}"
                );
            }
        }
    }

    #[test]
    fn a_gait_is_gone_up_one_at_a_time_and_never_flickers_on_the_way() {
        let seen = paces(7.0, &[0.0], 3.0);
        let mut changes = 0;
        for pair in seen.windows(2) {
            if pair[0] != pair[1] {
                changes += 1;
            }
        }
        // Standing, walk, run, sprint: three changes and no more.
        assert_eq!(changes, 3, "{seen:?}");
    }

    #[test]
    fn a_peer_that_stops_is_standing_within_a_few_packets() {
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut at = start;
        for i in 0..40 {
            at = start + Duration::from_millis(50 * i);
            pacer.heard([4.2 * 0.05 * i as f32, 0.0, 0.0], at);
        }
        assert_eq!(pacer.pace(at), Some(Pace::Run));
        let stopped = [4.2 * 0.05 * 39.0, 0.0, 0.0];
        // Its packets go on arriving, and say the same place.
        let mut standing_after = None;
        for i in 1..=6 {
            let at = at + Duration::from_millis(50 * i);
            pacer.heard(stopped, at);
            if pacer.pace(at).is_none() && standing_after.is_none() {
                standing_after = Some(i);
            }
        }
        assert_eq!(standing_after, Some(3), "three unmoved packets at 20 a second");
        assert_eq!(pacer.speed(), 0.0);
    }

    #[test]
    fn a_repeated_position_from_a_slow_sender_is_not_a_stop() {
        // A sender at 12 frames a second sends 20 packets a second: every
        // other packet or so repeats the one before.
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut walked = 0;
        for i in 0..80u32 {
            let t = i as f32 * 0.05;
            let frame = (t * 12.0).floor() / 12.0;
            let at = start + Duration::from_secs_f32(t);
            pacer.heard([1.4 * frame, 0.0, 0.0], at);
            if i > 20 && pacer.pace(at) == Some(Pace::Walk) {
                walked += 1;
            }
        }
        assert_eq!(walked, 59, "it walks through every repeated packet");
    }

    #[test]
    fn a_teleport_and_a_silence_are_not_a_sprint() {
        let start = Instant::now();
        let mut pacer = Pacer::new();
        for i in 0..20 {
            pacer.heard([1.4 * 0.05 * i as f32, 0.0, 0.0], start + Duration::from_millis(50 * i));
        }
        let at = start + Duration::from_millis(1000);
        pacer.heard([500.0, 0.0, 0.0], at);
        assert_eq!(pacer.pace(at), None, "a jump across the map is not a gait");

        let mut pacer = Pacer::new();
        for i in 0..20 {
            pacer.heard([1.4 * 0.05 * i as f32, 0.0, 0.0], start + Duration::from_millis(50 * i));
        }
        let last = start + Duration::from_millis(950);
        assert_eq!(pacer.pace(last), Some(Pace::Walk));
        // The packets stop coming: the double must not walk on for ever.
        assert_eq!(pacer.pace(last + Duration::from_millis(700)), None);
    }

    #[test]
    fn the_tour_shows_every_way_once_a_round() {
        for (legs_test, expect) in [(1u8, &TOUR[..]), (2, &LONG_TOUR[..]), (9, &LONG_TOUR[..])] {
            let ways = ways(legs_test);
            let seen: Vec<u8> =
                (0..ways.len()).map(|i| tour(i as f32 * LAP + 1.0, ways).mode).collect();
            assert_eq!(seen, expect);
            // The round starts again after the last way.
            let again = tour(ways.len() as f32 * LAP + 0.5, ways);
            assert_eq!((again.way, again.of, again.mode), (0, ways.len(), 1));
        }
        // The short tour is the ways whose natives have run in game, the walk
        // order first; the forced state is only in the long one, last.
        assert_eq!(TOUR, [1, 6, 7, 0]);
        assert_eq!(LONG_TOUR[..4], TOUR);
        let mut all = LONG_TOUR.to_vec();
        all.sort_unstable();
        assert_eq!(all, [0, 1, 2, 3, 4, 5, 6, 7]);
        for mode in all {
            assert_ne!(way_name(mode), "unknown");
        }
        let step = tour(LAP + 4.0, &TOUR);
        assert_eq!((step.lap, step.way, step.mode), (1, 1, 6));
        assert!((step.t - 4.0).abs() < 1e-4 && (step.left - (LAP - 4.0)).abs() < 1e-4);
    }

    #[test]
    fn a_lap_walks_runs_and_sprints_the_line_without_a_jump() {
        let dt = 0.01f32;
        for lap in 0..4u32 {
            let mut fastest = 0.0f32;
            let mut speeds = std::collections::BTreeSet::new();
            let mut t = 0.0;
            let mut before = along(lap, 0.0).0;
            while t + dt < LAP {
                t += dt;
                let (s, _) = along(lap, t);
                assert!((0.0..=LINE).contains(&s), "on the line at {t}: {s}");
                let v = (s - before).abs() / dt;
                fastest = fastest.max(v);
                if v > 0.1 {
                    speeds.insert((v * 10.0).round() as i32);
                }
                before = s;
            }
            assert!(fastest < 7.2, "no jump in lap {lap}: {fastest}");
            for speed in SPEEDS {
                assert!(speeds.contains(&((speed * 10.0).round() as i32)), "lap {lap} goes at {speed}: {speeds:?}");
            }
            // The end of a lap is where the next one starts.
            let end = along(lap, LAP - 0.001).0;
            let next = along(lap + 1, 0.0).0;
            assert!((end - next).abs() < 0.01, "lap {lap} ends at {end}, the next starts at {next}");
        }
    }

    #[test]
    fn the_test_double_faces_the_way_it_goes() {
        for lap in 0..2u32 {
            let dt = 0.05f32;
            let mut t = dt;
            while t < LAP {
                let (a, _) = along(lap, t - dt);
                let (b, sign) = along(lap, t);
                if (b - a).abs() > 1e-4 {
                    assert_eq!((b - a).signum(), sign, "lap {lap} at {t}");
                }
                t += dt;
            }
        }
    }

    #[test]
    fn the_line_is_laid_across_the_players_view() {
        for h in [0.0f32, 0.7, 1.5708, 3.0, 4.4, 6.0] {
            let p = [100.0, -50.0, 12.5];
            let anchor = Anchor::facing(p, h);
            let centre = anchor.centre();
            // In front of the player (a heading looks along (-sin h, cos h)),
            // and at the height of their feet.
            let ahead = [centre[0] - p[0], centre[1] - p[1]];
            assert!((ahead[0] + h.sin() * AHEAD).abs() < 1e-3 && (ahead[1] - h.cos() * AHEAD).abs() < 1e-3);
            assert_eq!(centre[2], p[2]);
            let (a, _) = anchor.pose(0.0, 1.0);
            let (b, _) = anchor.pose(LINE, 1.0);
            let length = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
            assert!((length - LINE).abs() < 1e-3);
            // Across the view: at right angles to the way the player faces.
            let across = (b[0] - a[0]) * -h.sin() + (b[1] - a[1]) * h.cos();
            assert!(across.abs() < 1e-3);
            // A double going along it looks along it, both ways.
            for sign in [1.0f32, -1.0] {
                let (_, facing) = anchor.pose(3.0, sign);
                let looks = [-facing.sin(), facing.cos()];
                let goes = [(b[0] - a[0]) / LINE * sign, (b[1] - a[1]) / LINE * sign];
                assert!((looks[0] - goes[0]).abs() < 1e-3 && (looks[1] - goes[1]).abs() < 1e-3);
                assert!((0.0..std::f32::consts::TAU).contains(&facing));
            }
        }
    }

    #[test]
    fn the_far_double_goes_the_other_way_on_a_line_further_out() {
        let p = [10.0, 20.0, 5.0];
        for h in [0.0f32, 2.0, 5.0] {
            let near = Anchor::facing(p, h);
            let far = Anchor::facing_at(p, h, AHEAD + FAR);
            let (nc, fc) = (near.centre(), far.centre());
            assert!((flat_apart(nc, p) - AHEAD).abs() < 1e-3);
            assert!((flat_apart(fc, p) - (AHEAD + FAR)).abs() < 1e-3);
            let mut t = 0.0f32;
            while t < 3.0 * LAP {
                let (a, ha, _) = near.packet_on(t, false);
                let (b, hb, _) = far.packet_on(t, true);
                // Mirror images across the middle of the view, facing apart.
                let sa = along_line(&near, a);
                let sb = along_line(&far, b);
                assert!((sa + sb - LINE).abs() < 1e-2, "at {t}: {sa} and {sb}");
                assert!((crate::glide::shortest_angle(ha - hb).abs() - std::f32::consts::PI).abs() < 1e-3);
                t += 0.37;
            }
        }
    }

    fn flat_apart(a: [f32; 3], b: [f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
    }

    /// How far along `line` the point `q` is, from its first end.
    fn along_line(line: &Anchor, q: [f32; 3]) -> f32 {
        let (o, _) = line.pose(0.0, 1.0);
        (q[0] - o[0]) * line.dir[0] + (q[1] - o[1]) * line.dir[1]
    }

    #[test]
    fn a_sprinter_who_stops_is_not_put_on_a_run_first() {
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut at = start;
        let mut x = 0.0f32;
        for i in 0..60 {
            at = start + Duration::from_millis(50 * i);
            x = 7.0 * 0.05 * i as f32;
            pacer.heard([x, 0.0, 0.0], at);
        }
        assert_eq!(pacer.pace(at), Some(Pace::Sprint));
        for i in 1..=4 {
            let then = at + Duration::from_millis(50 * i);
            pacer.heard([x, 0.0, 0.0], then);
            let pace = pacer.pace(then);
            assert!(pace == Some(Pace::Sprint) || pace.is_none(), "packet {i} after the stop: {pace:?}");
        }
    }

    #[test]
    fn the_test_double_sends_twenty_packets_a_second() {
        let anchor = Anchor::facing([0.0, 0.0, 0.0], 0.0);
        // Inside one packet's time nothing changes; the next packet has moved.
        let (a, _, stamp_a) = anchor.packet(3.001);
        let (b, _, stamp_b) = anchor.packet(3.049);
        let (c, _, stamp_c) = anchor.packet(3.051);
        assert_eq!((a, stamp_a), (b, stamp_b));
        assert!(stamp_c > stamp_b && c != b);
        assert!((stamp_c - stamp_b - 1.0 / PACKETS).abs() < 1e-4);
        // And the pacer reads the walk, the run and the sprint off them.
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut frame = 0.0f32;
        while frame < LAP {
            let (p, _, stamp) = anchor.packet(frame);
            let at = start + Duration::from_secs_f32(stamp);
            pacer.heard(p, at);
            seen.insert(format!("{:?}", pacer.pace(start + Duration::from_secs_f32(frame))));
            frame += 1.0 / 27.0; // a 27 fps script fiber
        }
        assert_eq!(
            seen.into_iter().collect::<Vec<_>>(),
            ["None", "Some(Run)", "Some(Sprint)", "Some(Walk)"]
        );
    }
}

//! Walking a puppet along the segment two packets describe.
//!
//! The mod does not move a remote player when a packet lands: it draws it
//! *between* the last two packets, one frame at a time. Placing a puppet at
//! each packet and leaving it there is what reads as a teleport -- it stands
//! still, then a packet's worth of ground happens at once, five times a second
//! on a bad link and twenty on a good one.
//!
//! This is the arithmetic alone, so it is tested on the host: the game half
//! (`game.rs`) only asks for a position and hands it to the engine.

use std::time::Instant;

/// How far past the newest packet a puppet may be carried while it waits for
/// the next one, as a fraction of the last segment: a packet lost on the way
/// must neither freeze the puppet nor throw it across the street.
pub const LEAD: f32 = 0.25;

/// The segment the last two packets describe, and where inside it a frame sits.
#[derive(Debug, Clone, Copy)]
pub struct Glide {
    from: [f32; 3],
    from_h: f32,
    to: [f32; 3],
    to_h: f32,
    /// When the newest packet landed.
    at: Instant,
    /// How long the segment lasted, in seconds.
    span: f32,
    /// Whether a packet has landed yet: before the first one there is nothing
    /// to walk through.
    seen: bool,
}

impl Glide {
    /// A puppet waiting for its first packet, standing where it was made.
    pub fn new(p: [f32; 3], h: f32, now: Instant) -> Glide {
        Glide { from: p, from_h: h, to: p, to_h: h, at: now, span: 0.05, seen: false }
    }

    /// A packet landed: the segment in flight is over, this one starts here.
    pub fn packet(&mut self, p: [f32; 3], h: f32, now: Instant) {
        if self.seen {
            let span = now.duration_since(self.at).as_secs_f32();
            self.from = self.to;
            self.from_h = self.to_h;
            // A stall is not a slow walk: past half a second the segment ends
            // where it was, and the puppet waits for a real packet.
            self.span = span.clamp(0.01, 0.5);
        }
        self.to = p;
        self.to_h = h;
        self.at = now;
        self.seen = true;
    }

    /// Street actors have no local navigation. Drop implausible velocities
    /// after a stall, a teleport or two packets delivered in one burst.
    pub fn street_packet(&mut self, p: [f32; 3], h: f32, at: Instant, max_speed: f32) {
        let span = at.saturating_duration_since(self.at).as_secs_f32();
        self.packet(p, h, at);
        self.span = span.clamp(0.05, 1.0);
        if span > 1.2 || self.speed() > max_speed {
            self.from = p;
            self.from_h = h;
        }
    }

    /// Stop at the last confirmed pose, including when a packet goes missing.
    pub fn street_pose(&self, now: Instant) -> ([f32; 3], f32, [f32; 3]) {
        if now.saturating_duration_since(self.at).as_secs_f32() >= self.span {
            return (self.to, self.to_h, [0.0; 3]);
        }
        let (p, h) = self.sample(now);
        (p, h, self.velocity())
    }

    /// Where the puppet is drawn now, and which way it faces.
    pub fn sample(&self, now: Instant) -> ([f32; 3], f32) {        if !self.seen {
            return (self.to, self.to_h);
        }
        let age = now.duration_since(self.at).as_secs_f32().max(0.0);
        let t = (age / self.span.max(0.01)).min(1.0 + LEAD);
        let mut p = [0.0; 3];
        for i in 0..3 {
            p[i] = self.from[i] + (self.to[i] - self.from[i]) * t;
        }
        let h = (self.from_h + shortest_angle(self.to_h - self.from_h) * t)
            .rem_euclid(std::f32::consts::TAU);
        (p, h)
    }

    /// How fast the newest segment says the peer is going, in metres per second.
    pub fn speed(&self) -> f32 {
        if !self.seen || self.span <= 0.0 {
            return 0.0;
        }
        let dx = self.to[0] - self.from[0];
        let dy = self.to[1] - self.from[1];
        let dz = self.to[2] - self.from[2];
        (dx * dx + dy * dy + dz * dz).sqrt() / self.span
    }

    /// The velocity the newest segment implies, in metres per second on each
    /// axis.  The engine blends a ped's gait from the velocity it reads on the
    /// ped, so a puppet teleported with its velocity zeroed is a puppet the
    /// engine draws standing still.
    pub fn velocity(&self) -> [f32; 3] {
        if !self.seen || self.span <= 0.0 {
            return [0.0; 3];
        }
        let k = 1.0 / self.span;
        [
            (self.to[0] - self.from[0]) * k,
            (self.to[1] - self.from[1]) * k,
            (self.to[2] - self.from[2]) * k,
        ]
    }

    /// A point `metres` further along the way the peer is going: a walk task
    /// aimed there never arrives, so the engine keeps playing the gait instead
    /// of the ped standing at the end of a task that finished.  `None` when the
    /// peer is not going anywhere.
    pub fn carrot(&self, metres: f32) -> Option<[f32; 3]> {
        let (dx, dy) = (self.to[0] - self.from[0], self.to[1] - self.from[1]);
        let along = (dx * dx + dy * dy).sqrt();
        if along < 1.0e-3 {
            return None;
        }
        Some([
            self.to[0] + dx / along * metres,
            self.to[1] + dy / along * metres,
            self.to[2],
        ])
    }
}

/// The short way round from one heading to another, in radians.
pub fn shortest_angle(delta: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let mut d = delta.rem_euclid(tau);
    if d > std::f32::consts::PI {
        d -= tau;
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn street_motion_stops_at_the_host_and_turns_the_short_way() {
        let now = Instant::now();
        let mut g = Glide::new([0.0; 3], 6.2, now);
        g.street_packet([0.0; 3], 6.2, now, 60.0);
        let at = now + Duration::from_millis(200);
        g.street_packet([4.0, 0.0, 0.0], 0.1, at, 60.0);
        let (p, h, v) = g.street_pose(at + Duration::from_millis(100));
        assert_eq!(p, [2.0, 0.0, 0.0]);
        assert!(shortest_angle(h).abs() < 0.02);
        assert_eq!(v, [20.0, 0.0, 0.0]);
        assert_eq!(g.street_pose(at + Duration::from_secs(2)), ([4.0, 0.0, 0.0], 0.1, [0.0; 3]));
    }

    #[test]
    fn street_corrections_never_launch_a_ped() {
        let t = Instant::now();
        let mut g = Glide::new([0.0; 3], 0.0, t);
        g.street_packet([0.0; 3], 0.0, t, 12.0);
        let at = t + Duration::from_millis(5);
        g.street_packet([8.0; 3], 1.0, at, 12.0);
        assert_eq!(g.street_pose(at), ([8.0; 3], 1.0, [0.0; 3]));
        let later = at + Duration::from_secs(3);
        g.street_packet([9.0; 3], 2.0, later, 12.0);
        assert_eq!(g.street_pose(later), ([9.0; 3], 2.0, [0.0; 3]));
    }

    #[test]
    fn a_puppet_walks_the_segment_between_two_packets() {
        let t0 = Instant::now();
        let mut glide = Glide::new([0.0; 3], 0.0, t0);
        glide.packet([0.0; 3], 0.0, t0);
        // One packet 50 ms later, ten metres on: that is the segment.
        glide.packet([10.0, 0.0, 0.0], 0.5, t0 + Duration::from_millis(50));
        let (half, h) = glide.sample(t0 + Duration::from_millis(75));
        assert!((half[0] - 5.0).abs() < 1e-3, "halfway, got {}", half[0]);
        assert!((h - 0.25).abs() < 1e-3, "half the heading, got {h}");
        // A frame between two packets stays between them.
        let (start, _) = glide.sample(t0 + Duration::from_millis(50));
        assert!(start[0].abs() < 1e-3);
        let (end, _) = glide.sample(t0 + Duration::from_millis(100));
        assert!((end[0] - 10.0).abs() < 1e-3);
    }

    #[test]
    fn a_lost_packet_does_not_freeze_the_puppet() {
        let t0 = Instant::now();
        let mut glide = Glide::new([0.0; 3], 0.0, t0);
        glide.packet([0.0; 3], 0.0, t0);
        glide.packet([4.0, 0.0, 0.0], 0.0, t0 + Duration::from_millis(50));
        // A quarter of a segment past the packet, no more: it may not run away
        // while the next packet is late.
        let (late, _) = glide.sample(t0 + Duration::from_secs(1));
        assert!(late[0] > 4.0, "it kept moving, got {}", late[0]);
        assert!(late[0] <= 4.0 * (1.0 + LEAD) + 1e-3, "but not far, got {}", late[0]);
    }

    #[test]
    fn a_puppet_before_its_first_packet_stays_where_it_was_made() {
        let t0 = Instant::now();
        let glide = Glide::new([7.0, -3.0, 20.0], 1.5, t0);
        let (p, h) = glide.sample(t0 + Duration::from_secs(2));
        assert_eq!(p, [7.0, -3.0, 20.0]);
        assert_eq!(h, 1.5);
    }

    #[test]
    fn the_segment_says_how_fast_the_peer_is_going() {
        let t0 = Instant::now();
        let mut glide = Glide::new([0.0; 3], 0.0, t0);
        glide.packet([0.0; 3], 0.0, t0);
        // One metre in half a second is two metres a second.
        glide.packet([1.0, 0.0, 0.0], 0.0, t0 + Duration::from_millis(500));
        assert!((glide.speed() - 2.0).abs() < 1e-3, "got {}", glide.speed());
        let still = Glide::new([3.0; 3], 0.0, t0);
        assert_eq!(still.speed(), 0.0);
    }

    #[test]
    fn the_carrot_is_ahead_along_the_way_and_nowhere_when_still() {
        let t0 = Instant::now();
        let mut glide = Glide::new([0.0; 3], 0.0, t0);
        glide.packet([0.0, 0.0, 0.0], 0.0, t0);
        // Going straight up +Y: the carrot is twenty metres further up.
        glide.packet([0.0, 1.0, 0.0], 0.0, t0 + Duration::from_millis(50));
        let ahead = glide.carrot(20.0).unwrap();
        assert!(ahead[0].abs() < 1e-3);
        assert!((ahead[1] - 21.0).abs() < 1e-3, "got {}", ahead[1]);
        // A peer standing still has no way to go, so no task to aim.
        let still = Glide::new([4.0, 5.0, 6.0], 0.0, t0);
        assert!(still.carrot(20.0).is_none());
    }

    #[test]
    fn the_segment_says_which_way_and_how_fast_the_peer_moves() {
        let t0 = Instant::now();
        let mut glide = Glide::new([0.0; 3], 0.0, t0);
        glide.packet([0.0; 3], 0.0, t0);
        // Two metres up +Y in half a second: four metres a second that way.
        glide.packet([0.0, 2.0, 0.0], 0.0, t0 + Duration::from_millis(500));
        let v = glide.velocity();
        assert!(v[0].abs() < 1e-3 && (v[1] - 4.0).abs() < 1e-3, "got {v:?}");
        assert!((glide.speed() - 4.0).abs() < 1e-3);
        assert_eq!(Glide::new([1.0; 3], 0.0, t0).velocity(), [0.0; 3]);
    }

    #[test]
    fn a_heading_takes_the_short_way_round() {
        let pi = std::f32::consts::PI;
        assert!((shortest_angle(0.5) - 0.5).abs() < 1e-5);
        assert!((shortest_angle(-0.5) + 0.5).abs() < 1e-5);
        assert!((shortest_angle(2.0 * pi - 0.5) + 0.5).abs() < 1e-5);
        assert!((shortest_angle(3.0 * pi / 2.0) + pi / 2.0).abs() < 1e-5);
    }
}

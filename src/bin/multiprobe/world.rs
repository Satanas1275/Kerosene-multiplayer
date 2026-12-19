//! A deterministic host for exercising the real client's street replication.
use super::{Arc, Config, Duration, Gun, Instant, Live, Local, Shared, model, net};
use kerosene_multi::{entities::Seen, proto::World};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Baseline,
    Full,
    Reduced,
    Empty,
    Silence,
}

fn phase(s: u64) -> Phase {
    match s % 95 {
        0..=9 => Phase::Baseline,
        10..=39 | 65..=79 => Phase::Full,
        40..=54 => Phase::Reduced,
        55..=64 => Phase::Empty,
        _ => Phase::Silence,
    }
}

struct Scene {
    origin: [f32; 3],
    heading: f32,
    start: Instant,
    last: Option<Phase>,
    hp: i32,
    respawn: Option<Instant>,
}

impl Scene {
    fn point(&self, right: f32, forward: f32) -> [f32; 3] {
        let (sin, cos) = self.heading.sin_cos();
        [
            self.origin[0] + right * cos - forward * sin,
            self.origin[1] + right * sin + forward * cos,
            self.origin[2],
        ]
    }

    fn street(&self, t: f32, stage: Phase) -> Option<Vec<Seen>> {
        match stage {
            Phase::Baseline | Phase::Silence => return None,
            Phase::Empty => return Some(Vec::new()),
            _ => (),
        }
        let h = self.heading;
        let mut list = Vec::with_capacity(5);
        // Three parallel 20 m walks, at 1.6 m/s with staggered turns.
        for (i, key) in ["g_m_m_guardia_00", "a_f_o_beach_00", "g_f_m_guardia_00"]
            .iter()
            .enumerate()
        {
            let progress = (t * 1.6 + i as f32 * 13.).rem_euclid(40.);
            let right = 10. - (progress - 20.).abs();
            let facing = h + if progress < 20. { -1. } else { 1. } * std::f32::consts::FRAC_PI_2;
            let mut ped = Seen::ped(
                model::key(key),
                self.point(right, 7. + 2. * i as f32),
                facing.rem_euclid(std::f32::consts::TAU),
            );
            ped.hp = 200;
            list.push(ped);
            if stage == Phase::Reduced {
                break;
            }
        }
        // Opposite points on one loop, behind the pedestrians. Tangent heading
        // matches the game's forward vector (-sin h, cos h).
        for (i, key) in ["banshee", "buffalo"].iter().enumerate() {
            let a = t * 0.5 + i as f32 * std::f32::consts::PI;
            list.push(Seen::vehicle(
                model::key(key),
                self.point(10. * a.cos(), 25. + 10. * a.sin()),
                (h + a).rem_euclid(std::f32::consts::TAU),
            ));
            if stage == Phase::Reduced {
                break;
            }
        }
        Some(list)
    }

    fn publish(&mut self, shared: &Shared, now: Instant, clock: bool) {
        let elapsed = now.duration_since(self.start);
        let stage = phase(elapsed.as_secs());
        let list = self.street(elapsed.as_secs_f32(), stage);
        if self.last != Some(stage) {
            println!(
                "world: t={}s {stage:?} expected={} (host avatar and drivers excluded)",
                elapsed.as_secs(),
                list.as_ref()
                    .map_or_else(|| "no street packets".into(), |l| l.len().to_string())
            );
            self.last = Some(stage);
        }
        // This headless host has no physics. Test the reported impact against
        // a small standing target, never a ray continuing through a wall.
        let target = self.point(0., 4.);
        if self.respawn.is_some_and(|at| now >= at) {
            self.hp = 200;
            self.respawn = None;
            println!("world: target respawned");
        }
        for (_, shot) in shared.take_shots() {
            if self.hp <= 0 || shot.w == 0 || shot.dm <= 0 {
                continue;
            }
            let [x, y, z] = shot.p;
            let near = (x - target[0]).hypot(y - target[1]) <= 0.48;
            if near && (-1.1..=1.9).contains(&(z - target[2])) {
                self.hp = (self.hp - shot.dm.min(90)).max(0);
                println!("world: simulated hit, target hp={}", self.hp);
                if self.hp == 0 {
                    self.respawn = Some(now + Duration::from_secs(5));
                }
            } else {
                println!("world: shot received, impact outside target");
            }
        }
        shared.set_local(Some(Local {
            p: target,
            h: (self.heading + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU),
            alive: self.hp > 0,
            hp: self.hp,
            at: now,
            vehicle: None,
            look: None,
            gun: Gun::default(),
        }));
        shared.set_local_remotes(list);
        shared.set_local_world(clock.then(|| World::at(12, 0, 0, 0)));
    }
}

// Read only new client diagnostics. Avoid treating old log lines as a result.
struct Tail {
    path: PathBuf,
    offset: u64,
    partial: String,
}
impl Tail {
    fn new(path: PathBuf) -> Self {
        let offset = path.metadata().map_or(0, |m| m.len());
        Self {
            path,
            offset,
            partial: String::new(),
        }
    }
    fn poll(&mut self) -> std::io::Result<()> {
        let mut file = std::fs::File::open(&self.path)?;
        if file.metadata()?.len() < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut buf = Vec::new();
        file.take(65536).read_to_end(&mut buf)?;
        self.offset += buf.len() as u64;
        self.partial.push_str(&String::from_utf8_lossy(&buf));
        while let Some(end) = self.partial.find('\n') {
            let line = &self.partial[..end];
            if let Some(at) = line
                .find("entities:")
                .or_else(|| line.find("combat:"))
                .or_else(|| line.find("no ped: entity "))
            {
                println!("client: {}", line[at..].trim_end());
            }
            self.partial.drain(..=end);
        }
        if self.partial.len() > 8192 {
            self.partial.clear();
        }
        Ok(())
    }
}

pub fn run(cfg: Config, seconds: u64, clock: bool, client_log: Option<String>) {
    let shared = Arc::new(Shared::new());
    let netted = shared.clone();
    let live = Arc::new(Live::new(Default::default(), Default::default(), cfg));
    let mut tail = client_log.map(|path| Tail::new(path.into()));
    println!(
        "world: waiting for one player. Join on foot in a flat open area, facing the test street."
    );
    if clock {
        println!("world: clock noon, wanted level zero, weather unchanged");
    }
    std::thread::spawn(move || net::run(netted, live, Arc::new(|line| println!("{line}"))));
    let start = Instant::now();
    let mut scene: Option<(String, String, Scene)> = None;
    let mut next_log = start;
    let mut log_failed = false;
    while start.elapsed().as_secs() < seconds {
        let now = Instant::now();
        let status = shared.status();
        let peers = shared.peers();
        let guest = peers.iter().find(|(_, p)| {
            !p.is_host
                && p.alive
                && p.seen.elapsed() < Duration::from_secs(2)
                && p.p.iter().all(|v| v.is_finite())
                && p.h.is_finite()
        });
        if let Some((uid, p)) = guest.filter(|_| status.connected && status.role == "host") {
            if scene
                .as_ref()
                .is_none_or(|(room, id, _)| room != &status.lobby || id != uid)
            {
                scene = Some((
                    status.lobby.clone(),
                    uid.clone(),
                    Scene {
                        origin: p.p,
                        heading: p.h,
                        start: now,
                        last: None,
                        hp: 200,
                        respawn: None,
                    },
                ));
                println!("world: scene anchored at first client position");
            }
            if let Some((_, _, s)) = &mut scene {
                s.publish(&shared, now, clock);
            }
        } else if scene.take().is_some() {
            shared.set_local(None);
            shared.set_local_remotes(None);
            shared.set_local_world(None);
            println!("world: waiting for a fresh client position");
        }
        if let Some(t) = &mut tail
            && now >= next_log
        {
            next_log = now + Duration::from_secs(1);
            match t.poll() {
                Err(e) if !log_failed => {
                    eprintln!("client log unavailable: {e}");
                    log_failed = true;
                }
                Ok(()) => log_failed = false,
                _ => (),
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerosene_multi::entities::{Change, MISSES, PED, Tracker, VEHICLE};

    fn scene() -> Scene {
        Scene {
            origin: [10., 20., 30.],
            heading: 0.,
            start: Instant::now(),
            last: None,
            hp: 200,
            respawn: None,
        }
    }

    #[test]
    fn simulated_target_counts_impacts_once_and_respawns() {
        use kerosene_multi::proto::Shot;
        let mut s = scene();
        let shared = Shared::new();
        let t = s.start;
        let origin = s.origin;
        let hit = Shot::new(1, origin, s.point(0., 4.), 80);
        shared.push_shot("client", Shot::new(1, origin, s.point(0., 2.), 50));
        shared.push_shot("client", hit);
        s.publish(&shared, t, false);
        assert_eq!(shared.local().unwrap().hp, 120);
        s.publish(&shared, t, false);
        assert_eq!(shared.local().unwrap().hp, 120);
        for _ in 0..2 {
            shared.push_shot("client", hit);
        }
        s.publish(&shared, t, false);
        assert!(!shared.local().unwrap().alive);
        s.publish(&shared, t + Duration::from_secs(5), false);
        assert!(shared.local().unwrap().alive);
        assert_eq!(shared.local().unwrap().hp, 200);
    }

    #[test]
    fn client_tracks_the_same_actors_then_retires_them() {
        let s = scene();
        let mut tracker = Tracker::new();
        let frame = |time: u64| s.street(time as f32, phase(time)).unwrap();
        let full = frame(10);
        assert_eq!(
            full.iter().map(|e| e.k).collect::<Vec<_>>(),
            [PED, PED, PED, VEHICLE, VEHICLE]
        );
        assert_eq!(tracker.step(&full).len(), 5);
        let moved = frame(11);
        assert_ne!(moved[0].p, full[0].p);
        assert_ne!(moved[3].p, full[3].p);
        assert!(
            tracker
                .step(&moved)
                .iter()
                .all(|c| matches!(c, Change::Moved(_)))
        );
        for (t, n) in [(40, 2), (55, 0), (65, 5)] {
            for _ in 0..MISSES {
                tracker.step(&frame(t));
            }
            assert_eq!(tracker.len(), n);
        }
    }

    #[test]
    fn silence_stops_street_packets_but_keeps_host_connected() {
        let mut s = scene();
        let shared = Shared::new();
        for (t, n) in [
            (0, None),
            (10, Some(5)),
            (40, Some(2)),
            (55, Some(0)),
            (65, Some(5)),
            (80, None),
            (105, Some(5)),
        ] {
            s.publish(&shared, s.start + Duration::from_secs(t), false);
            assert_eq!(shared.local_remotes().map(|l| l.len()), n);
            assert!(shared.local_world().is_none());
            assert_eq!(shared.local().unwrap().p, [10., 24., 30.]);
        }
    }

    #[test]
    fn cars_keep_separation_and_walkers_cross_the_street() {
        let s = scene();
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        for i in 0..250 {
            let t = i as f32 * 0.1;
            let now = s.street(t, Phase::Full).unwrap();
            let next = s.street(t + 0.1, Phase::Full).unwrap();
            min = min.min(now[0].p[0]);
            max = max.max(now[0].p[0]);
            let (a, b) = (now[3], now[4]);
            assert!(((a.p[0] - b.p[0]).hypot(a.p[1] - b.p[1]) - 20.).abs() < 0.01);
            for j in 3..5 {
                let v = now[j];
                let forward =
                    (next[j].p[1] - v.p[1]) * v.h.cos() - (next[j].p[0] - v.p[0]) * v.h.sin();
                assert!((forward - 0.5).abs() < 0.01);
                assert!(v.p[1] - s.origin[1] >= 15.);
            }
        }
        assert!(max - min > 19.5);
    }

    #[test]
    fn rotated_street_and_optional_clock() {
        let mut s = scene();
        s.heading = std::f32::consts::FRAC_PI_2;
        let shared = Shared::new();
        s.publish(&shared, s.start + Duration::from_secs(12), true);
        assert_eq!(shared.local_world().unwrap().tm, [12, 0]);
        let list = shared.local_remotes().unwrap();
        assert!((list[0].p[0] - 3.).abs() < 0.001);
        assert!(list.iter().all(|e| e.m != 0 && e.p[2] == 30.));
        let wire = serde_json::to_string(&list).unwrap();
        assert_eq!(serde_json::from_str::<Vec<Seen>>(&wire).unwrap(), list);
    }
}

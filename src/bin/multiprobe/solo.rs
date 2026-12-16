//! Solo checks use the real host packets. No access to game memory or saves.
use super::{Duration, Gun, Instant, Local, Ride, model};
use kerosene_multi::{appearance::Appearance, share::Peer};
use std::path::Path;

pub fn hosted_room(text: &str, age: Duration) -> Result<(String, String), &'static str> {
    let get = |key| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.trim())
            .unwrap_or("")
    };
    if age > Duration::from_secs(8) || get("state") != "connected" || get("role") != "host" {
        return Err("no live local host in status.ini");
    }
    let (room, node) = (get("room"), get("node_id"));
    if !room.starts_with("public::") || room.len() <= 8 || node.is_empty() {
        return Err("no public lobby ID and node in status.ini");
    }
    Ok((room.into(), node.into()))
}

pub fn read_room(path: &Path) -> Result<(String, String), String> {
    read_status(path).map(|(room, _)| room)
}

fn read_status(path: &Path) -> Result<((String, String), String), String> {
    let age = path
        .metadata()
        .and_then(|m| m.modified())
        .map_err(|e| e.to_string())?
        .elapsed()
        .map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let room = hosted_room(&text, age).map_err(String::from)?;
    let report = text
        .lines()
        .find_map(|s| s.strip_prefix("solo_check="))
        .unwrap_or_default();
    Ok((room, report.into()))
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Auto,
    Mirror,
    Alternate,
    Previous,
    Outside,
}
impl Mode {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "auto" => Some(Self::Auto),
            "mirror" => Some(Self::Mirror),
            "alternate" => Some(Self::Alternate),
            "previous" => Some(Self::Previous),
            "outside" => Some(Self::Outside),
            _ => None,
        }
    }
}

pub fn host(peers: &[(String, Peer)], now: Instant) -> Option<(&str, &Peer)> {
    let mut candidates = peers.iter().filter(|(_, peer)| {
        peer.is_host && now.saturating_duration_since(peer.seen) < Duration::from_secs(2)
    });
    let (uid, peer) = candidates.next()?;
    if candidates.next().is_some() || !peer.alive {
        return None;
    }
    Some((uid, peer))
}

#[derive(Default)]
pub struct Scenario {
    uid: String,
    since: Option<Instant>,
    current: Option<Appearance>,
    previous: Option<Appearance>,
    last: Option<(Mode, Option<Appearance>, Option<u64>)>,
}

impl Scenario {
    pub fn step(
        &mut self,
        uid: &str,
        peer: &Peer,
        now: Instant,
        mode: Mode,
        alternate: u64,
        away: f32,
    ) -> Local {
        if self.uid != uid {
            *self = Self {
                uid: uid.into(),
                ..Self::default()
            };
        }
        let elapsed = now.duration_since(*self.since.get_or_insert(now)).as_secs();
        if self.current != peer.look {
            if self.current.is_some_and(|look| look.outfit.is_some()) {
                self.previous = self.current;
            }
            self.current = peer.look;
        }
        let car = peer
            .vehicle
            .filter(|r| !r.passenger && r.id != 0 && r.m != 0);
        // Keep the seat throughout a drive. No timed exits into moving traffic.
        let phase = match mode {
            Mode::Auto if peer.vehicle.is_some() => Mode::Mirror,
            Mode::Auto => match elapsed % 60 {
                15..=24 => Mode::Alternate,
                40..=49 if self.previous.is_some() => Mode::Previous,
                _ => Mode::Mirror,
            },
            other => other,
        };
        let look = match phase {
            Mode::Previous => self.previous.or(self.current),
            Mode::Alternate => {
                let model = if self.current.is_some_and(|a| a.model == alternate) {
                    model::key("player_story000_00")
                } else {
                    alternate
                };
                Some(Appearance {
                    model,
                    outfit: None,
                })
            }
            _ => self.current,
        };
        let vehicle = car.filter(|_| phase != Mode::Outside).map(|ride| Ride {
            passenger: true,
            ..ride
        });
        let (p, h) = if let Some(car) = vehicle {
            (car.p, car.h)
        } else {
            // Stand facing the host. On exit stay beside the car, clear of its path.
            let (origin, heading) = peer.vehicle.map_or((peer.p, peer.h), |r| (r.p, r.h));
            let angle = if peer.vehicle.is_some() {
                heading - std::f32::consts::FRAC_PI_2
            } else {
                heading
            };
            let distance = away.max(3.0);
            (
                [
                    origin[0] - angle.sin() * distance,
                    origin[1] + angle.cos() * distance,
                    origin[2],
                ],
                (angle + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU),
            )
        };
        let state = (phase, look, vehicle.map(|r| r.id));
        if self.last != Some(state) {
            let pieces = look
                .and_then(|a| a.outfit)
                .map(|out| out.pieces().count().to_string())
                .unwrap_or_else(|| "unknown".into());
            println!(
                "solo: phase={phase:?} model={:016X} items={pieces} passenger={} car={:016X}",
                look.map_or(0, |a| a.model),
                vehicle.is_some(),
                vehicle.map_or(0, |r| r.id)
            );
            self.last = Some(state);
        }
        Local {
            p,
            h,
            hp: 200,
            alive: true,
            at: now,
            look,
            vehicle,
            gun: Gun::default(),
        }
    }
}

pub fn run(
    cfg: super::Config,
    seconds: u64,
    status: Option<String>,
    control: Option<String>,
    alternate: u64,
    away: f32,
) {
    use super::{Arc, Live, Shared, net};
    let expected = (cfg.lobby_room.clone(), cfg.node_id.clone());
    let shared = Arc::new(Shared::new());
    let netted = shared.clone();
    let live = Arc::new(Live::new(Default::default(), Default::default(), cfg));
    std::thread::spawn(move || net::run(netted, live, Arc::new(|line| println!("{line}"))));
    let mut scene = Scenario::default();
    let mut mode = Mode::Auto;
    let start = Instant::now();
    let mut check = start;
    let mut last_ok = start;
    let mut active = false;
    let mut last_command = String::new();
    let mut last_report = String::new();
    while start.elapsed().as_secs() < seconds {
        let now = Instant::now();
        if now >= check {
            check = now + Duration::from_millis(500);
            if let Some(path) = &status {
                match read_status(Path::new(path)) {
                    Ok((room, report)) if room == expected => {
                        last_ok = now;
                        if report != last_report {
                            if !report.is_empty() {
                                println!("solo: game {report}");
                            }
                            last_report = report;
                        }
                    }
                    Err(_) if now.duration_since(last_ok) < Duration::from_secs(3) => (),
                    _ => {
                        println!("solo: local host session ended or changed, stopping");
                        break;
                    }
                }
            }
            if let Some(path) = &control
                && let Ok(text) = std::fs::read_to_string(path)
                && text != last_command
            {
                if text.trim() == "stop" {
                    break;
                }
                if let Some(next) = Mode::parse(&text) {
                    mode = next;
                } else {
                    eprintln!("solo: unknown command, keeping {mode:?}");
                }
                last_command = text;
            }
        }
        let peers = shared.peers();
        let host = host(&peers, now);
        if active != host.is_some() {
            active = host.is_some();
            println!("solo: live host={active}");
        }
        shared.set_local(host.map(|(uid, peer)| scene.step(uid, peer, now, mode, alternate, away)));
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerosene_multi::{appearance::Outfit, proto::State};

    fn player(now: Instant) -> Peer {
        let mut outfit = Outfit::default();
        outfit.0[0] = 0xFEDCBA9876543210;
        Peer {
            is_host: true,
            name: "host".into(),
            p: [1.0, 2.0, 3.0],
            h: 0.0,
            hp: 200,
            alive: true,
            seen: now,
            look: Some(Appearance {
                model: 55,
                outfit: Some(outfit),
            }),
            vehicle: None,
            gun: Gun::default(),
        }
    }

    #[test]
    fn only_a_current_public_host_can_be_selected() {
        let text = "state=connected\r\nrole=host\r\nroom=public::one\r\nnode_id=eu\r\n";
        assert_eq!(
            hosted_room(text, Duration::ZERO),
            Ok(("public::one".into(), "eu".into()))
        );
        assert!(hosted_room(text, Duration::from_secs(10)).is_err());
        for v in [
            text.replace("host", "client"),
            text.replace("connected", "off"),
            text.replace("public::one", ""),
            text.replace("node_id=eu", ""),
        ] {
            assert!(hosted_room(&v, Duration::ZERO).is_err());
        }
    }

    #[test]
    fn public_room_never_follows_the_first_guest_or_a_stale_host() {
        let now = Instant::now();
        let mut peers = vec![("a".into(), player(now)), ("z".into(), player(now))];
        assert!(host(&peers, now).is_none());
        peers[0].1.is_host = false;
        assert_eq!(host(&peers, now).unwrap().0, "z");
        assert!(host(&peers, now + Duration::from_secs(3)).is_none());
        peers[1].1.alive = false;
        assert!(host(&peers, now).is_none());
    }

    #[test]
    fn model_and_outfit_follow_changes_and_reset_between_hosts() {
        let now = Instant::now();
        let mut scene = Scenario::default();
        let mut p = player(now);
        let mut sample = |uid, peer: &Peer, s| {
            scene.step(uid, peer, now + Duration::from_secs(s), Mode::Auto, 77, 3.)
        };
        let first = sample("a", &p, 0);
        assert_eq!(first.look, p.look);
        assert_eq!(first.p, [1., 5., 3.]);
        assert_eq!(
            sample("a", &p, 16).look,
            Some(Appearance {
                model: 77,
                outfit: None
            })
        );
        p.look.as_mut().unwrap().outfit.as_mut().unwrap().0[0] = 123;
        assert_eq!(sample("a", &p, 26).look, p.look);
        assert_eq!(sample("a", &p, 42).look, first.look);
        assert_eq!(sample("a", &p, 51).look, p.look);
        assert_eq!(sample("b", &p, 52).look, p.look);
        assert_eq!(sample("b", &p, 94).look, p.look);
    }

    #[test]
    fn board_move_exit_and_switch_same_model_without_advertising_a_driver() {
        let now = Instant::now();
        let mut p = player(now);
        let mut scene = Scenario::default();
        let mut car = Ride {
            id: u64::MAX,
            m: 7,
            p: [3., 4., 5.],
            h: 0.5,
            passenger: false,
        };
        for (i, id) in [u64::MAX, u64::MAX, 123].into_iter().enumerate() {
            car.id = id;
            car.p[0] += 10.;
            p.vehicle = Some(car);
            let local = scene.step(
                "a",
                &p,
                now + Duration::from_secs(18 * i as u64),
                Mode::Auto,
                77,
                3.,
            );
            assert_eq!(local.look, p.look);
            assert_eq!(local.p, car.p);
            assert_eq!(local.h, car.h);
            let packet = State::alive("sync-bot", local.p, local.h, 200, true)
                .with_ride(local.vehicle.unwrap())
                .value();
            assert!(packet.get("v").is_none());
            assert!(
                car.carries(
                    serde_json::from_value::<State>(packet)
                        .unwrap()
                        .ride()
                        .unwrap()
                )
            );
        }
        let later = now + Duration::from_secs(40);
        let outside = scene.step("a", &p, later, Mode::Outside, 77, 3.);
        assert!(outside.vehicle.is_none());
        assert_ne!(outside.p, car.p);
        for vehicle in [
            None,
            Some(Ride { id: 0, ..car }),
            Some(Ride {
                passenger: true,
                ..car
            }),
        ] {
            p.vehicle = vehicle;
            assert!(
                scene
                    .step("a", &p, later, Mode::Auto, 77, 3.)
                    .vehicle
                    .is_none()
            );
        }
    }
}

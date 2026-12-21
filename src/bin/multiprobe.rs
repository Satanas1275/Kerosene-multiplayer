//! The mod's network half without the game: connect, create or join a lobby,
//! relay a fake ped, and print what arrives.
//!
//! ```text
//! multiprobe --world-host --seconds 1800   # join this bot as a client
//! multiprobe --solo --status /path/to/Multi/status.ini --seconds 1800
//! multiprobe --create --seconds 30
//! multiprobe --create --public       # a listed lobby, no code
//! multiprobe --join ABC123 --seconds 30
//! multiprobe --room public::... --seconds 30   # a lobby from the list
//! multiprobe --join ABC123 --bot     # a virtual player walking round you
//! multiprobe --create --bot --drive  # a fake host that is in a car
//! multiprobe --room public::... --bot --drive --car infernus   # in that car
//! multiprobe --room public::... --bot --drive --away 25   # a lap 25 m out
//! ```
//!
//! `--bot` is the one that spares a second game: it joins the lobby the game
//! created, watches where the game's player is in the relay, and walks a ped in
//! a circle around them. One game, one tiny command, a moving remote player.
//!
//! With `--drive` the ped is reported sitting in a car.  Without `--car` the
//! car's model is the one the game's own player was last seen in, so the model
//! is one this build certainly has -- a name invented here may not exist and
//! the game would then have no car to draw.
//!
//! It is what the integration test drives, and it runs both natively (OpenSSL)
//! and under Wine (the SChannel path the game will use).

#[path = "multiprobe/solo.rs"]
mod solo;
#[path = "multiprobe/world.rs"]
mod world;

use std::sync::Arc;
use std::time::{Duration, Instant};

use kerosene_multi::config::Config;
use kerosene_multi::entities;
use kerosene_multi::live::Live;
use kerosene_multi::model;
use kerosene_multi::net;
use kerosene_multi::proto::{Gun, Ride};
use kerosene_multi::share::{Local, Shared};

/// Where the virtual player walks: a slow circle round `centre`, always facing
/// it, so the ped is in plain sight from wherever the game's player looks.
/// A lap around `centre` at `radius` metres.  The radius is the caller's: at
/// three metres the ped walks through the player's own capsule, which reads as
/// the double stuttering inside them, so a test that watches from a distance
/// asks for more.
/// Radians per second of the bot's lap: one lap in about ten seconds.
const TURN: f32 = 0.6;

/// A lap at a given angular speed, so the ped crosses at the pace the caller
/// wants: a walk, a run or a sprint, for the mod's `gait`.
fn orbit_at(centre: [f32; 3], t: f32, radius: f32, turn: f32) -> ([f32; 3], f32) {
    let angle = t * turn;
    let (cos, sin) = (angle.cos(), angle.sin());
    (
        [centre[0] + cos * radius, centre[1] + sin * radius, centre[2]],
        // The engine's heading, in radians, with forward `(-sin h, cos h)`:
        // Kerosene's own `headingTo` is `atan2(-dx, dy)`, and `animals.cpp`
        // pushes a pounce along `(-sin h, cos h)`.  This lap's velocity is
        // `(-sin, cos)` times the radius, so the heading is the angle itself --
        // getting the sign wrong is what made the ped turn on the spot.
        angle.rem_euclid(std::f32::consts::TAU),
    )
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg = Config::default();
    let mut seconds = if args.iter().any(|a| a == "--solo" || a == "--world-host") { 1800u64 } else { 25u64 };
    let mut code: Option<String> = None;
    let mut name = String::new();
    let mut bot = false;
    let mut drive = false;
    let mut solo = false;
    let mut world_host = false;
    let mut client_log = None;
    let mut clock = false;
    let mut status = None;
    let mut control = None;
    let mut alternate = model::key("g_m_m_guardia_00");
    let mut car: Option<String> = None;
    // How far the bot keeps from the game's player: three metres is the default
    // and walks through them; more is for watching without being walked into.
    let mut away = 3.0f32;
    // Metres per second along the lap; the default is the old angular speed.
    let mut speed = 0.0f32;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut value = || {
            i += 1;
            args.get(i).cloned().unwrap_or_default()
        };
        match arg {
            "--solo" => solo = true,
            "--world-host" => world_host = true,
            "--client-log" => client_log = Some(value()),
            "--clock" => clock = true,
            "--status" => status = Some(value()),
            "--control" => control = Some(value()),
            "--alternate" => alternate = model::key(&value()),
            "--create" => code = None,
            "--public" => cfg.lobby_public = true,
            "--join" => {
                let c = value();
                cfg.lobby_code = c.to_ascii_uppercase();
                code = Some(cfg.lobby_code.clone());
            }
            // A listed lobby, by the id the list shows (its node, if you know
            // it, is `--node`).
            "--room" => {
                let room = value();
                cfg.lobby_room = room.clone();
                code = Some(room);
            }
            "--bot" | "--dummy" => bot = true,
            // Report a car around the ped, so the sync check sees a player in
            // one without a game driving anything.
            "--drive" => drive = true,
            // Which car the bot is in, by model name (or 0x.. key): the car's
            // model must be one the game has, so the default mirrors the game.
            "--car" => {
                drive = true;
                car = Some(value());
            }
            "--away" => away = value().parse().unwrap_or(away).clamp(1.0, 500.0),
            // How fast the ped crosses: 1.5 walks, 4.5 runs, 7 sprints.
            "--speed" => speed = value().parse::<f32>().unwrap_or(0.0).clamp(0.0, 30.0),
            "--name" => name = value(),
            "--seconds" => seconds = value().parse().unwrap_or(seconds),
            "--nodes" => cfg.nodes_url = value(),
            "--node" => cfg.node_id = value(),
            "--hz" => cfg.sync_hz = value().parse().unwrap_or(cfg.sync_hz).clamp(1, 30),
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    if world_host || client_log.is_some() || clock {
        if !world_host || solo || drive || bot || control.is_some() || status.is_some()
            || args.iter().any(|a| matches!(a.as_str(), "--room" | "--join" | "--alternate" | "--away" | "--speed"))
        {
            eprintln!("use --world-host [--public] [--node ID] [--clock] [--client-log FILE] [--seconds N]");
            std::process::exit(2);
        }
        cfg.name = if name.is_empty() { "world-bot".into() } else { name };
        cfg.enabled = true;
        cfg.entities = true;
        cfg.max_players = 2;
        return world::run(cfg, seconds, clock, client_log);
    }
    if solo || status.is_some() || control.is_some() || args.iter().any(|a| a == "--alternate") {
        let fail = |why: &str| -> ! {
            eprintln!("solo: {why}");
            std::process::exit(2)
        };
        if !solo || drive || bot || args.iter().any(|a| matches!(a.as_str(), "--create" | "--public")) {
            fail("use --solo with --status FILE, --room ID or --join CODE, without --drive or --bot");
        }
        if let Some(path) = &status {
            if code.is_some() { fail("--status selects the lobby automatically"); }
            (cfg.lobby_room, cfg.node_id) = solo::read_room(std::path::Path::new(path))
                .unwrap_or_else(|why| fail(&why));
        }
        if cfg.lobby_room.is_empty() == cfg.lobby_code.is_empty() {
            fail("specify exactly one existing lobby");
        }
        if !away.is_finite() || alternate == 0 { fail("invalid distance or model"); }
        cfg.name = if name.is_empty() { "sync-bot".into() } else { name };
        cfg.enabled = true;
        println!("solo: joining host room={} node={}", cfg.lobby_room, cfg.node_id);
        return solo::run(cfg, seconds, status, control, alternate, away);
    }
    if bot && name.is_empty() {
        name = "bot".into();
    }
    cfg.name = name;
    // The mod ships off and waits for its switch; a probe asked for on the
    // command line is that switch.
    cfg.enabled = true;

    println!(
        "probe: starting game={} nodes={} lobby_code={} sync_hz={} bot={}",
        cfg.game_id,
        cfg.nodes_url,
        if !cfg.lobby_room.is_empty() {
            cfg.lobby_room.as_str()
        } else if code.is_some() {
            cfg.lobby_code.as_str()
        } else if cfg.lobby_public {
            "(create, public)"
        } else {
            "(create)"
        },
        cfg.sync_hz,
        if bot { 1 } else { 0 }
    );
    if drive {
        match &car {
            Some(name) => println!("probe: in a car ({})", model::hex(model::key(name))),
            None => println!("probe: in the game player's own car, once one is seen"),
        }
    }
    if bot {
        println!(
            "probe: bot mode: walking {away} m around the game's player; ctrl-c to stop"
        );
    }
    // A lap asked for at a speed turns at that speed over its own radius.
    let turn = if speed > 0.0 { speed / away } else { TURN };

    let shared = Arc::new(Shared::new());
    let started = Instant::now();

    // A stand-in for the script fiber.  In bot mode the ped circles the first
    // other player the relay reports, which in the one-game setup is the game's
    // own player; while none has spoken it sends nothing at all, so the ped
    // appears beside you instead of flying there from an invented position.
    // The car model to report: the one given, else the last one the game's own
    // player was seen in (`--drive` without `--car`).
    let fixed = car.as_deref().map(model::key).filter(|key| *key != 0);
    use std::hash::{BuildHasher, RandomState};
    let bot_car_id = RandomState::new().hash_one(started).max(1);
    let mirrored = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let fiber = Arc::clone(&shared);
    let seen_car = Arc::clone(&mirrored);
    let mut centre = None;
    std::thread::spawn(move || loop {
        let peers = fiber.peers();
        let followed = peers.first().map(|(_, peer)| peer);
        // Keep the lap fixed when the game player enters the bot's own
        // vehicle. Chasing its passenger would move the centre every packet.
        if !drive || !peers.iter().any(|(_, p)| p.vehicle.is_some_and(|r| r.passenger && r.id == bot_car_id)) {
            centre = followed.map(|peer| peer.p);
        }
        let t = started.elapsed().as_secs_f32();
        if drive
            && fixed.is_none()
            && let Some(peer) = followed
            && let Some(ride) = peer.vehicle
            && !ride.passenger && ride.m != 0
            && seen_car.swap(ride.m, std::sync::atomic::Ordering::Relaxed) != ride.m
        {
            println!("probe: the game's player is in 0x{:016X}, driving one", ride.m);
        }
        let pose = match (bot, centre) {
            (true, Some(centre)) => Some(orbit_at(centre, t, away, turn)),
            (true, None) => None,
            (false, _) => Some((
                [100.0 + 5.0 * t.cos(), 200.0 + 5.0 * t.sin(), 30.0],
                t % std::f32::consts::TAU,
            )),
        };
        let mirrored_car = mirrored.load(std::sync::atomic::Ordering::Relaxed);
        let vehicle = pose.filter(|_| drive).map(|(p, h)| Ride {
            m: fixed.unwrap_or(if mirrored_car != 0 {
                mirrored_car
            } else {
                model::key("banshee")
            }),
            // Four metres ahead of the ped, along the engine's forward
            // `(-sin h, cos h)`, pointing the way it faces.
            p: [p[0] - 4.0 * h.sin(), p[1] + 4.0 * h.cos(), p[2]],
            h,
            // Assign the bot its own stable vehicle ID so a human can board it.
            id: bot_car_id,
            ..Ride::default()
        });
        fiber.set_local(pose.map(|(p, h)| Local {
            p,
            h,
            hp: 200,
            alive: true,
            at: Instant::now(),
            look: None,
            vehicle,
            gun: Gun::default(),
        }));
        std::thread::sleep(Duration::from_millis(50));
    });

    let log: net::Log = Arc::new(|line: &str| println!("{line}"));
    let netted = Arc::clone(&shared);
    // No files: the probe keeps the settings it was started with (the mod's own
    // ones belong to the game, not to this process).
    let live = Arc::new(Live::new(std::path::PathBuf::new(), std::path::PathBuf::new(), cfg.clone()));
    std::thread::spawn(move || net::run(netted, live, log));

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut last = String::new();
    let mut world_line = String::new();
    let mut seen_peer = false;
    while Instant::now() < deadline {
        let status = shared.status();
        let peers = shared.peers();
        let line = format!(
            "probe: connected={} node={} code={} room={} ping={} peers={} players={}",
            status.connected,
            status.node,
            if status.code.is_empty() { "-" } else { status.code.as_str() },
            if status.room.is_empty() { "-" } else { status.room.as_str() },
            status.ping_ms,
            peers.len(),
            status.players.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(",")
        );
        if line != last || !peers.is_empty() {
            println!("{line}");
            last = line.clone();
        }
        for (uid, peer) in &peers {
            seen_peer = true;
            println!(
                "probe: peer uid={uid} name={} p=({:.1},{:.1},{:.1}) h={:.2} hp={} alive={} ride={}",
                peer.name,
                peer.p[0],
                peer.p[1],
                peer.p[2],
                peer.h,
                peer.hp,
                peer.alive,
                peer.vehicle
                    .map(|ride| format!(
                        "0x{:016X}@({:.1},{:.1},{:.1})",
                        ride.m, ride.p[0], ride.p[1], ride.p[2]
                    ))
                    .unwrap_or_else(|| "-".into())
            );
        }
        // The host's own street, as its packets describe it: the model keys it
        // reads with GET_ENTITY_MODEL, which are the ones this client is asked
        // to stream in.
        if let Some(list) = shared.remotes() {
            let mut line = String::new();
            for seen in &list {
                let kind = if seen.k == entities::VEHICLE { "car" } else { "ped" };
                line.push_str(&format!(" {kind}:0x{:016X}", seen.m));
            }
            if line != world_line {
                world_line = line.clone();
                println!("probe: the host's world ({}):{line}", list.len());
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    let status = shared.status();
    println!(
        "probe: done connected={} code={} room={} peers={} seen_peer={}",
        status.connected,
        status.code,
        status.room,
        shared.peers().len(),
        seen_peer
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bot_keeps_its_distance_and_faces_the_way_it_walks() {
        let centre = [10.0, -20.0, 30.0];
        for t in [0.0, 1.0, 2.5, 7.75] {
            let (p, h) = orbit_at(centre, t, 3.0, TURN);
            // Out from the centre, and along the lap's tangent: a lap goes
            // (-sin, cos) where the radial is (cos, sin), so the tangent of a
            // radial (rx, ry) is (-ry, rx).
            let (rx, ry) = (p[0] - centre[0], p[1] - centre[1]);
            let len = (rx * rx + ry * ry).sqrt();
            assert!((len - 3.0).abs() < 1e-4);
            assert!((p[2] - centre[2]).abs() < f32::EPSILON);
            // A heading of `h` looks along `(-sin h, cos h)`: that must be the
            // lap's tangent, `(-ry, rx)` over the radius.
            assert!((-h.sin() - -ry / len).abs() < 1e-4, "t={t} forward x");
            assert!((h.cos() - rx / len).abs() < 1e-4, "t={t} forward y");
        }
    }

    #[test]
    fn the_bot_is_never_in_the_same_place_twice_in_a_lap() {
        assert_ne!(
            orbit_at([0.0; 3], 0.0, 3.0, TURN).0,
            orbit_at([0.0; 3], 1.0, 3.0, TURN).0
        );
    }

    #[test]
    fn the_bot_keeps_the_distance_it_is_given() {
        let centre = [4.0, 5.0, 6.0];
        for t in [0.0, 1.3, 9.0] {
            let (p, _) = orbit_at(centre, t, 25.0, TURN);
            let (dx, dy) = (p[0] - centre[0], p[1] - centre[1]);
            assert!(((dx * dx + dy * dy).sqrt() - 25.0).abs() < 1e-3);
        }
    }

    #[test]
    fn a_lap_asked_for_at_a_speed_crosses_at_that_speed() {
        // `--speed` turns at the speed over the lap's own radius.
        let centre = [0.0; 3];
        let (radius, speed) = (25.0f32, 1.6f32);
        let step = 0.25;
        let (a, _) = orbit_at(centre, 0.0, radius, speed / radius);
        let (b, _) = orbit_at(centre, step, radius, speed / radius);
        let crossed = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt() / step;
        assert!((crossed - speed).abs() < 0.05, "crossed {crossed}");
    }
}

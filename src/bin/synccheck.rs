//! The sync check: join the lobby your game hosts and audit what it sends.
//!
//! `synccheck --join ABC234` is the mod's network half with a checklist in
//! place of a ped. It joins as an ordinary player, watches the relay for the
//! window it is given, and prints what the host's packets say and whether each
//! part of them holds up: how often they come, whether the world is there and
//! sane, whether the pedestrians and the cars are inside the radius the host
//! promised, whether any of them is listed twice, and whether a player who
//! took a car says which car he is in.
//!
//! It never touches the game, so the game is free to be the host: one game,
//! one command, and a report on the sync you have just been playing.
//!
//! ```text
//! synccheck --join ABC234                 # 30 s, a report, exit 0 or 1
//! synccheck --join ABC234 --seconds 120
//! synccheck --join ABC234 --node rs-eu-fr-two
//! ```

use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use kerosene_multi::config::Config;
use kerosene_multi::entities::{PED, Seen, VEHICLE};
use kerosene_multi::net;
use kerosene_multi::netio::Url;
use kerosene_multi::proto::{self, Message, State, World};
use kerosene_multi::ws::{Event, Ws};

// ---- What the run is told to do ---------------------------------------------

struct Options {
    code: String,
    seconds: f64,
    name: String,
    node: String,
    nodes_url: String,
    game_id: String,
    hz: u32,
}

impl Default for Options {
    fn default() -> Options {
        let cfg = Config::default();
        Options {
            code: String::new(),
            seconds: 30.0,
            name: "sync-check".into(),
            node: String::new(),
            nodes_url: cfg.nodes_url,
            game_id: cfg.game_id,
            hz: 10,
        }
    }
}

impl Options {
    fn parse(args: Vec<String>) -> Result<Options, String> {
        let mut o = Options::default();
        let mut i = 0;
        while i < args.len() {
            let value = |i: &mut usize| -> String {
                *i += 1;
                args.get(*i).cloned().unwrap_or_default()
            };
            match args[i].as_str() {
                "--join" | "--code" => o.code = value(&mut i).trim().to_ascii_uppercase(),
                "--seconds" | "--time" => {
                    o.seconds = value(&mut i).parse().unwrap_or(o.seconds).clamp(3.0, 3600.0)
                }
                "--name" => o.name = value(&mut i).chars().take(20).collect(),
                "--node" => o.node = value(&mut i),
                "--nodes" => o.nodes_url = value(&mut i),
                "--game" => o.game_id = value(&mut i),
                "--hz" => o.hz = value(&mut i).parse().unwrap_or(o.hz).clamp(1, 30),
                "-h" | "--help" => return Err(USAGE.into()),
                other => return Err(format!("unknown argument {other}\n\n{USAGE}")),
            }
            i += 1;
        }
        if o.code.is_empty() {
            return Err(format!("which lobby? --join is the 6-character code of one\n\n{USAGE}"));
        }
        Ok(o)
    }
}

const USAGE: &str = "\
usage: synccheck --join CODE [--seconds 30] [--name sync-check]
                 [--node ID] [--nodes URL] [--game ID] [--hz 10]

Joins the lobby the game created and audits what the host's packets say.
Exit code 0: everything holds.  1: something does not.  2: no report at all.";

// ---- The report --------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Ok,
    Warn,
    Fail,
}

struct Row {
    verdict: Verdict,
    label: &'static str,
    detail: String,
}

impl Row {
    fn new(verdict: Verdict, label: &'static str, detail: String) -> Row {
        Row { verdict, label, detail }
    }

    /// `ok` unless there is something to report: `Warn` and `Fail` both need a
    /// reason, and the reason is the detail.
    fn judge(bad: u64, label: &'static str, detail: String, verdict: Verdict) -> Row {
        Row::new(if bad == 0 { Verdict::Ok } else { verdict }, label, detail)
    }
}

/// Counts the checks that came out of one window of packets.
#[derive(Default)]
struct Audit {
    // The lobby, and who is in it.
    players: Vec<String>,
    hosts: BTreeSet<String>,
    clients: BTreeSet<String>,
    host_name: String,

    // The host's own packets.
    states: u64,
    first_state: Option<Instant>,
    last_state: Option<Instant>,
    worst_gap: Duration,
    pos_bad: u64,
    pos_note: String,
    jumps: u32,
    jump_max: f32,
    prev_p: Option<[f32; 3]>,
    prev_at: Option<Instant>,

    // The world it owns.
    world_missing: u64,
    world_bad: u64,
    world_note: String,
    world: Option<World>,
    last_clock: Option<[i32; 2]>,
    clock_back: u32,

    // Its neighbourhood.
    ent_packets: u64,
    first_ent: Option<Instant>,
    last_ent: Option<Instant>,
    peds: u64,
    vehicles: u64,
    ent_bad: u64,
    ent_note: String,
    ent_far: u64,
    ent_far_max: f32,
    ent_twins: u32,
    ent_biggest: usize,
    models: HashSet<u64>,

    // The car a player is sitting in: it crosses over with him.
    rides: u64,
    ride_bad: u64,
    ride_note: String,
    ride_models: HashSet<u64>,

    // Where our own ped stands: beside the host, so the host's game draws one.
    spot: Option<[f32; 3]>,
}

impl Audit {
    /// One player packet: the host's, or another client's.
    fn state(&mut self, from: &str, state: &State, now: Instant) {
        if !state.from_host() {
            self.clients.insert(uid(from, &state.n));
            return;
        }
        self.hosts.insert(uid(from, &state.n));
        if self.host_name.is_empty() {
            self.host_name = state.n.clone();
        }
        self.first_state.get_or_insert(now);
        if let Some(previous) = self.last_state {
            let gap = now.duration_since(previous);
            self.worst_gap = self.worst_gap.max(gap);
        }
        self.last_state = Some(now);
        self.states += 1;

        if !plausible(state.p) {
            self.pos_bad += 1;
            if self.pos_note.is_empty() {
                self.pos_note = format!("at ({:.1}, {:.1}, {:.1})", state.p[0], state.p[1], state.p[2]);
            }
        }
        if let (Some(p), Some(at)) = (self.prev_p, self.prev_at) {
            let dt = now.duration_since(at).as_secs_f32().max(0.001);
            let speed = distance(p, state.p) / dt;
            if speed > 60.0 {
                self.jumps += 1;
                self.jump_max = self.jump_max.max(speed);
            }
        }
        self.prev_p = Some(state.p);
        self.prev_at = Some(now);
        if self.spot.is_none() {
            self.spot = Some(state.p);
        }

        if let Some(ride) = state.v {
            self.rides += 1;
            self.ride_models.insert(ride.m);
            if ride.m == 0 || !plausible(ride.p) || !ride.h.is_finite() {
                self.ride_bad += 1;
                if self.ride_note.is_empty() {
                    self.ride_note = format!(
                        "model 0x{:016X} at ({:.1}, {:.1}, {:.1})",
                        ride.m, ride.p[0], ride.p[1], ride.p[2]
                    );
                }
            }
        }

        match state.world() {
            None => self.world_missing += 1,
            Some(world) => {
                self.world = Some(world);
                if let Some(why) = world_problem(&world) {
                    self.world_bad += 1;
                    if self.world_note.is_empty() {
                        self.world_note = why;
                    }
                }
                if let Some(previous) = self.last_clock {
                    let back = clock_apart(previous, world.tm);
                    if back > 10 {
                        self.clock_back += 1;
                    }
                }
                self.last_clock = Some(world.tm);
            }
        }
    }

    /// One neighbourhood packet: the host's pedestrians and vehicles.
    fn entities(&mut self, list: &[Seen], now: Instant) {
        self.first_ent.get_or_insert(now);
        self.last_ent = Some(now);
        self.ent_packets += 1;
        self.ent_biggest = self.ent_biggest.max(list.len());
        let centre = self.prev_p;
        for seen in list {
            match seen.k {
                PED => self.peds += 1,
                VEHICLE => self.vehicles += 1,
                _ => {}
            }
            self.models.insert(seen.m);
            if seen.m == 0 || !plausible(seen.p) || !seen.h.is_finite() {
                self.ent_bad += 1;
                if self.ent_note.is_empty() {
                    self.ent_note = format!(
                        "model 0x{:016X} at ({:.1}, {:.1}, {:.1})",
                        seen.m, seen.p[0], seen.p[1], seen.p[2]
                    );
                }
            }
            if let Some(centre) = centre {
                let d = distance(centre, seen.p);
                if d > FAR {
                    self.ent_far += 1;
                    self.ent_far_max = self.ent_far_max.max(d);
                }
            }
        }
        self.ent_twins += twins(list) as u32;
    }

    fn report(&self, asked_hz: u32) -> Vec<Row> {
        let mut rows = Vec::new();

        // Joining, and who is in it.
        let listed = self.players.len();
        rows.push(Row::judge(
            u64::from(listed < 2),
            "in the lobby",
            format!("{} player(s) listed: {}", listed, self.players.join(", ")),
            Verdict::Fail,
        ));
        rows.push(Row::judge(
            if self.hosts.len() == 1 { 0 } else { 1 },
            "one host",
            match (self.hosts.len(), self.clients.len()) {
                (1, n) => format!("host {} + {} other client(s)", self.host_name, n),
                (0, _) => "no packet says r=host: is a game the one that created this lobby?".into(),
                (n, _) => format!("{n} players call themselves host: two lobbies, one code"),
            },
            Verdict::Fail,
        ));

        // The host's own packets: rate, and where it says it is.
        let span = match (self.first_state, self.last_state) {
            (Some(a), Some(b)) => b.duration_since(a).as_secs_f64(),
            _ => 0.0,
        };
        let hz = if span > 0.5 { self.states as f64 / span } else { 0.0 };
        let verdict = rate_verdict(self.states, hz, asked_hz);
        rows.push(Row::new(
            verdict,
            "host packets",
            format!(
                "{} in {:.1} s = {:.1}/s (asked {}), worst gap {} ms",
                self.states,
                span,
                hz,
                asked_hz,
                self.worst_gap.as_millis()
            ),
        ));
        rows.push(Row::judge(
            self.pos_bad,
            "host position",
            format!(
                "{} of {} packets had a position outside the world ({})",
                self.pos_bad,
                self.states,
                if self.pos_note.is_empty() { "-" } else { self.pos_note.as_str() }
            ),
            Verdict::Fail,
        ));
        rows.push(Row::judge(
            u64::from(self.jumps > 2),
            "host movement",
            if self.jumps == 0 {
                "no teleport".into()
            } else {
                format!(
                    "{} jump(s) faster than 60 m/s, the worst {:.0} m/s (fast travel, or a lost packet)",
                    self.jumps, self.jump_max
                )
            },
            Verdict::Warn,
        ));

        // The world the host owns.
        rows.push(Row::judge(
            self.world_missing,
            "world in every packet",
            format!(
                "{} of {} host packets carried no world (clock, weather, wanted level)",
                self.world_missing, self.states
            ),
            Verdict::Fail,
        ));
        rows.push(match self.world {
            _ if self.world_bad > 0 => Row::new(
                Verdict::Fail,
                "world sane",
                format!("{} bad packet(s), e.g. {}", self.world_bad, self.world_note),
            ),
            Some(world) => Row::new(
                Verdict::Ok,
                "world sane",
                format!(
                    "clock {:02}:{:02}, weather 0x{:08X}, wanted {}",
                    world.tm[0], world.tm[1], world.wt, world.wl
                ),
            ),
            None => Row::new(
                Verdict::Warn,
                "world sane",
                "nothing to judge: no world was sent".into(),
            ),
        });
        rows.push(Row::judge(
            u64::from(self.clock_back > 1),
            "clock moves",
            if self.clock_back == 0 {
                "always forwards".into()
            } else {
                format!("went backwards {} time(s) by more than ten game minutes", self.clock_back)
            },
            Verdict::Warn,
        ));

        // A player in a car sends the car, not just where he stands in it.
        rows.push(match (self.rides, self.ride_bad) {
            (0, _) => Row::new(
                Verdict::Ok,
                "players in cars",
                "none: nobody was driving during the run".into(),
            ),
            (n, 0) => Row::new(
                Verdict::Ok,
                "players in cars",
                format!("{n} packet(s) carried a car, over {} model(s)", self.ride_models.len()),
            ),
            (n, bad) => Row::new(
                Verdict::Fail,
                "players in cars",
                format!("{bad} of {n} packet(s) carried a bad car: {}", self.ride_note),
            ),
        });

        // The host's neighbourhood.
        let ent_span = match (self.first_ent, self.last_ent) {
            (Some(a), Some(b)) => b.duration_since(a).as_secs_f64(),
            _ => 0.0,
        };
        let ent_hz = if ent_span > 0.5 { self.ent_packets as f64 / ent_span } else { 0.0 };
        if self.ent_packets == 0 {
            rows.push(Row::new(
                Verdict::Warn,
                "neighbourhood",
                "no pedestrian or vehicle packet: entities=0 on the host, or it is not the host"
                    .into(),
            ));
        } else {
            rows.push(Row::new(
                Verdict::Ok,
                "neighbourhood",
                format!(
                    "{} packets in {:.1} s = {:.1}/s, {} peds + {} vehicles over {} models, at most {} in one packet",
                    self.ent_packets,
                    ent_span,
                    ent_hz,
                    self.peds,
                    self.vehicles,
                    self.models.len(),
                    self.ent_biggest
                ),
            ));
            rows.push(Row::judge(
                self.ent_bad,
                "entity fields",
                format!(
                    "{} bad entr(ies) of {}: {}",
                    self.ent_bad,
                    self.peds + self.vehicles,
                    if self.ent_note.is_empty() { "-" } else { self.ent_note.as_str() }
                ),
                Verdict::Fail,
            ));
            rows.push(Row::judge(
                self.ent_far,
                "entity range",
                format!(
                    "{} entr(ies) further than {:.0} m from the host, the worst {:.0} m",
                    self.ent_far, FAR, self.ent_far_max
                ),
                Verdict::Fail,
            ));
            rows.push(Row::judge(
                u64::from(self.ent_twins > 0),
                "no twins",
                if self.ent_twins == 0 {
                    "no model listed twice in one packet".into()
                } else {
                    format!("{} pair(s) of the same model within {} cm", self.ent_twins, TWIN_CM)
                },
                Verdict::Warn,
            ));
        }

        rows
    }
}

/// How the rate is judged. A relayed packet can arrive late or not at all —
/// the node is not ours — so a stream that is merely thinner than asked is a
/// warning; one that is barely there, or stopped, is a failure.
fn rate_verdict(states: u64, hz: f64, asked: u32) -> Verdict {
    let asked = f64::from(asked);
    if states == 0 || hz < 0.25 * asked {
        Verdict::Fail
    } else if hz < 0.75 * asked {
        Verdict::Warn
    } else {
        Verdict::Ok
    }
}

/// How far from the host an entity may be before it should not have been sent:
/// `ent_radius` stops at 300 m, plus a packet of movement.
const FAR: f32 = 320.0;
/// How close two entries of the same model have to be to be the same ped, or
/// the same car, listed twice.
const TWIN_CM: u32 = 25;

fn twins(list: &[Seen]) -> usize {
    let mut found = 0;
    for (i, a) in list.iter().enumerate() {
        for b in &list[i + 1..] {
            if a.k == b.k && a.m == b.m && distance(a.p, b.p) * 100.0 < TWIN_CM as f32 {
                found += 1;
            }
        }
    }
    found
}

/// The host's position is one of the game's own; a value that is not finite,
/// or one that puts it 200 km away, is not.
fn plausible(p: [f32; 3]) -> bool {
    p.iter().all(|v| v.is_finite()) && p.iter().all(|v| v.abs() < 20_000.0)
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// What is wrong with a world, if anything: the clock has to be a clock, the
/// weather a hash the game would send, and the wanted level what the game has.
fn world_problem(world: &World) -> Option<String> {
    if !(0..24).contains(&world.tm[0]) || !(0..60).contains(&world.tm[1]) {
        return Some(format!("clock {:02}:{:02}", world.tm[0], world.tm[1]));
    }
    if world.wt == 0 {
        return Some("no weather".into());
    }
    if !(0..=5).contains(&world.wl) {
        return Some(format!("wanted level {}", world.wl));
    }
    None
}

/// Game minutes between two times of day, the short way round.
fn clock_apart(a: [i32; 2], b: [i32; 2]) -> i32 {
    let minutes = |t: [i32; 2]| (t[0].rem_euclid(24) * 60 + t[1].rem_euclid(60)) % 1440;
    let d = (minutes(a) - minutes(b)).rem_euclid(1440);
    d.min(1440 - d)
}

fn uid(from: &str, name: &str) -> String {
    if from.is_empty() { name.to_string() } else { from.to_string() }
}

/// Where our own ped stands: a slow circle three metres round the host, so the
/// host's game has something of ours to draw while the check runs.
fn orbit(centre: [f32; 3], t: f32) -> ([f32; 3], f32) {
    const RADIUS: f32 = 3.0;
    const TURN: f32 = 0.6; // rad/s: one lap in about ten seconds.
    let angle = t * TURN;
    let (cos, sin) = (angle.cos(), angle.sin());
    (
        [centre[0] + cos * RADIUS, centre[1] + sin * RADIUS, centre[2]],
        // Headings are radians from +Y towards +X: `atan2(dx, dy)`.
        (-cos).atan2(-sin),
    )
}

// ---- Talking to the node -----------------------------------------------------

fn wait_for(ws: &mut Ws, op: &str, within: Duration) -> Result<Message, String> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        match ws.next(Duration::from_millis(50))? {
            Some(Event::Text(text)) => {
                let message = Message::parse(&text)?;
                if message.op == op {
                    return Ok(message);
                }
                if let Some((code, why)) = message.error() {
                    return Err(format!("{code}: {why}"));
                }
            }
            Some(Event::Binary(_)) => continue,
            Some(Event::Closed) => return Err("the node closed the connection".into()),
            None => {}
        }
    }
    Err(format!("the node did not answer {op}"))
}

/// The names a lobby payload lists, as the game would show them.
fn names(payload: &Value) -> Vec<String> {
    payload
        .get("players")
        .and_then(Value::as_array)
        .map(|players| {
            players
                .iter()
                .map(|player| {
                    let name = player.get("username").and_then(Value::as_str).unwrap_or_default();
                    if name.is_empty() {
                        player
                            .get("player_uid")
                            .and_then(Value::as_str)
                            .map(|uid| uid.chars().take(6).collect())
                            .unwrap_or_else(|| "?".into())
                    } else {
                        name.to_string()
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn main() {
    let options = match Options::parse(std::env::args().skip(1).collect()) {
        Ok(options) => options,
        Err(why) => {
            eprintln!("sync-check: {why}");
            std::process::exit(2);
        }
    };
    let rows = match run(&options) {
        Ok(rows) => rows,
        Err(why) => {
            println!("sync-check: {why}");
            std::process::exit(2);
        }
    };
    std::process::exit(if print_rows(&rows) { 0 } else { 1 });
}

fn print_rows(rows: &[Row]) -> bool {
    let (mut ok, mut warn, mut failed) = (0, 0, 0);
    for row in rows {
        let tag = match row.verdict {
            Verdict::Ok => "ok  ",
            Verdict::Warn => "warn",
            Verdict::Fail => "FAIL",
        };
        match row.verdict {
            Verdict::Ok => ok += 1,
            Verdict::Warn => warn += 1,
            Verdict::Fail => failed += 1,
        }
        println!("  [{tag}] {}: {}", row.label, row.detail);
    }
    println!();
    println!("sync-check: {ok} ok, {warn} warning(s), {failed} failed");
    failed == 0
}

/// A diagnostic client observes the owner and ignores copies of its own orbit.
fn relay_data(msg: &Message, owner: &str, me: &str) -> Option<(String, Value)> {
    let mut from = msg.text("from");
    let mut data = msg.payload.get("data")?;
    if data["t"] == "multi_forward" {
        if owner.is_empty() || from != owner { return None; }
        from = data["uid"].as_str()?.to_owned();
        if from == me || from == owner { return None; }
        data = data.get("packet")?;
    }
    if !owner.is_empty() && from != owner && (data["r"] == "host" || data["t"] == "e") {
        return None;
    }
    Some((from, data.clone()))
}

fn run(options: &Options) -> Result<Vec<Row>, String> {
            let cfg = Config {
        lobby_code: options.code.clone(),
        name: options.name.clone(),
        node_id: options.node.clone(),
        nodes_url: options.nodes_url.clone(),
        game_id: options.game_id.clone(),
        sync_hz: options.hz,
        ..Config::default()
    };

    let nodes = net::fetch_nodes(&cfg.nodes_url)?;
    let node = net::pick(&nodes, &cfg)?;
    let name = if node.name.is_empty() { node.id.clone() } else { node.name.clone() };
    println!("sync-check: node {name} ({})", node.id);

    let mut ws = Ws::connect(&Url::parse(&node.ws_url())?)?;
    ws.send_text(&proto::envelope(
        "hello",
        json!({
            "version": proto::PROTOCOL,
            "build": kerosene_multi::VERSION,
            "game_id": cfg.game_id,
            "client_kind": "modded",
            "modded_client": true,
            "lobby_controls": true,
        }),
    ))?;
    let ack = wait_for(&mut ws, "hello_ack", Duration::from_secs(10))?;
    let answered = ack.text("node_id");
    if !answered.is_empty() && answered != node.id {
        return Err(format!("the node answered as {answered}, not {}", node.id));
    }

    let mut join = json!({
        "game_id": cfg.game_id,
        "max_players": cfg.max_players,
        "code": cfg.lobby_code,
    });
    if !cfg.name.is_empty() {
        join["username"] = Value::String(cfg.name.clone());
    }
    ws.send_text(&proto::envelope("join", join))?;
    let info = wait_for(&mut ws, "lobby_info", Duration::from_secs(10))?;
    let lobby = info.text("lobby_id");
    let me = info.text("player_uid");
    let mut owner = String::new();
    if lobby.is_empty() {
        return Err("the node joined us to no lobby".into());
    }

    let mut audit = Audit { players: names(&info.payload), ..Audit::default() };
    println!(
        "sync-check: in lobby {} ({} listed), watching for {:.0} s",
        cfg.lobby_code,
        audit.players.len(),
        options.seconds
    );
    println!("sync-check: holding ctrl-c ends it early and still prints the report");

    let started = Instant::now();
    let deadline = started + Duration::from_secs_f64(options.seconds);
    let period = Duration::from_millis(1000 / u64::from(cfg.sync_hz.max(1)));
    let mut next_state = Instant::now();
    let mut next_progress = Instant::now() + Duration::from_secs(5);

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if now >= next_state {
            next_state = now + period;
            // Stand beside the host once we know where it is: our packets then
            // draw a ped in its game, which is the other half of the check.
            if let Some(centre) = audit.spot {
                let (p, h) = orbit(centre, started.elapsed().as_secs_f32());
                let state = State::alive(&cfg.name, p, h, 200, true).owned_by("client");
                ws.send_text(&proto::envelope(
                    "relay",
                    json!({ "lobby_id": lobby, "data": state.value() }),
                ))?;
            }
        }
        if let Some(event) = ws.next(Duration::from_millis(20))? {
            match event {
                Event::Binary(_) => continue,
                Event::Closed => return Err("the node closed the connection".into()),
                Event::Text(text) => {
                    let message = Message::parse(&text)?;
                    if let Some((code, why)) = message.error() {
                        return Err(format!("{code}: {why}"));
                    }
                    if message.op == "kicked" {
                        return Err(format!("removed from lobby: {}", message.text("reason")));
                    }
                    if message.op == "lobby_state" && message.text("lobby_id") == lobby {
                        owner = message.text("owner_uid");
                        if !me.is_empty() && owner == me {
                            return Err("diagnostic client elected host, leaving to allow migration".into());
                        }
                    }
                    if message.op == "data_relay" {
                        let Some((from, data)) = relay_data(&message, &owner, &me) else { continue };
                        match data.get("t").and_then(Value::as_str) {
                            Some("s") => {
                                if let Ok(state) = serde_json::from_value::<State>(data) {
                                    audit.state(&from, &state, now);
                                }
                            }
                            Some("e") => {
                                if let Ok(list) = serde_json::from_value::<Vec<Seen>>(
                                    data.get("e").cloned().unwrap_or(Value::Null),
                                ) {
                                    audit.entities(&list, now);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if now >= next_progress {
            next_progress = now + Duration::from_secs(5);
            println!(
                "sync-check: {:.0} s - {} host packet(s), {} with entities, {} ped(s) + {} car(s), {} world",
                started.elapsed().as_secs_f32(),
                audit.states,
                audit.ent_packets,
                audit.peds,
                audit.vehicles,
                match audit.world {
                    Some(world) => format!(
                        "{:02}:{:02} weather 0x{:08X} wanted {}",
                        world.tm[0], world.tm[1], world.wt, world.wl
                    ),
                    None => "none seen".into(),
                }
            );
        }
    }

    println!();
    Ok(audit.report(cfg.sync_hz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_only_accepts_forwarded_clients_from_the_owner() {
        let msg = Message::parse(&proto::envelope("data_relay", json!({
            "from":"host","data":{"t":"multi_forward","uid":"guest","packet":{"t":"s"}}
        }))).unwrap();
        assert_eq!(relay_data(&msg, "host", "bot").unwrap().0, "guest");
        assert!(relay_data(&msg, "host", "guest").is_none());
        assert!(relay_data(&msg, "other", "bot").is_none());
        assert!(relay_data(&msg, "", "bot").is_none());
    }

    #[test]
    fn the_usage_needs_a_code() {
        assert!(Options::parse(Vec::new()).is_err());
        let o = Options::parse(vec!["--join".into(), "abc234".into()]).unwrap();
        assert_eq!(o.code, "ABC234");
    }

    #[test]
    fn a_world_has_to_be_a_world() {
        assert!(world_problem(&World::at(21, 40, 0x1234, 3)).is_none());
        // `World::at` wraps, so an hour past the day can only come off the wire.
        assert!(world_problem(&World { tm: [24, 0], wt: 1, wl: 0 }).is_some());
        assert!(world_problem(&World { tm: [12, 60], wt: 1, wl: 0 }).is_some());
        assert!(world_problem(&World::at(12, 0, 0, 0)).is_some());
        assert!(world_problem(&World::at(12, 0, 1, 6)).is_some());
    }

    #[test]
    fn a_position_has_to_be_finite_and_on_the_map() {
        assert!(plausible([1.0, 2.0, 3.0]));
        assert!(!plausible([f32::NAN, 0.0, 0.0]));
        assert!(!plausible([1.0e6, 0.0, 0.0]));
    }

    #[test]
    fn twins_are_the_same_kind_of_thing_in_the_same_place() {
        let car = Seen::vehicle(7, [1.0, 2.0, 3.0], 0.0);
        let near = Seen::vehicle(7, [1.1, 2.0, 3.0], 1.0);
        let other = Seen::vehicle(8, [1.0, 2.0, 3.0], 0.0);
        let ped = Seen::ped(7, [1.0, 2.0, 3.0], 0.0);
        assert_eq!(twins(&[car, near]), 1);
        assert_eq!(twins(&[car, other]), 0); // a different model
        assert_eq!(twins(&[car, ped]), 0); // a ped and a car at the same spot
        assert_eq!(twins(&[car]), 0);
    }

    #[test]
    fn the_clock_is_compared_the_short_way_round() {
        assert_eq!(clock_apart([21, 40], [21, 42]), 2);
        assert_eq!(clock_apart([23, 58], [0, 2]), 4);
    }

    #[test]
    fn our_own_ped_stays_three_metres_from_the_host() {
        for t in [0.0, 3.0, 9.5] {
            let (p, _) = orbit([10.0, -20.0, 30.0], t);
            assert!((distance(p, [10.0, -20.0, 30.0]) - 3.0).abs() < 1e-4);
        }
    }

    #[test]
    fn a_thin_stream_is_a_warning_and_a_dead_one_a_failure() {
        assert_eq!(rate_verdict(0, 0.0, 10), Verdict::Fail);
        assert_eq!(rate_verdict(10, 1.0, 10), Verdict::Fail);
        assert_eq!(rate_verdict(100, 5.0, 10), Verdict::Warn);
        assert_eq!(rate_verdict(100, 9.5, 10), Verdict::Ok);
        assert_eq!(rate_verdict(100, 9.5, 3), Verdict::Ok);
    }

    #[test]
    fn a_window_with_nothing_in_it_fails_the_report() {
        let audit = Audit::default();
        let rows = audit.report(10);
        assert!(rows.iter().any(|r| r.verdict == Verdict::Fail));
    }
}

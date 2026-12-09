//! The connection: node list, lobby, and the relay loop.
//!
//! One thread owns the socket and does everything blocking; the script fiber
//! only reads and writes the [`Shared`] state. A disconnect is never fatal:
//! the loop backs off and dials again.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::Config;
use crate::entities::Seen;
use crate::live::Live;
use crate::netio::{self, Url};
use crate::proto::{self, Message, Node, NodesResponse, State};
use crate::share::{Peer, Shared};
use crate::ws::{Event, Ws};

/// Where the net thread writes what happened.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// What a session returns when the settings file changed under it: not a
/// failure, and no line to log as one.
const CHANGED: &str = "settings changed";

/// The role of the player whose lobby it is.
const HOST: &str = "host";

/// Connects, relays, and reconnects, for the life of the process.  The settings
/// are read again every round, so Kerosene's Multiplayer tab can switch the mod
/// off (nothing dialled, nothing drawn) or change the lobby under it.
pub fn run(shared: Arc<Shared>, live: Arc<Live>, log: Log) -> ! {
    let mut backoff = 2u64;
    loop {
        let cfg = live.config();
        if !cfg.enabled {
            shared.update(|s| {
                s.enabled = false;
                s.connected = false;
                s.error.clear();
                s.players.clear();
                s.role.clear();
                s.note = "Multi: off (press 1)".into();
            });
            shared.clear_peers();
            shared.set_world(None);
            shared.clear_remotes();
            backoff = 2;
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        shared.update(|s| s.enabled = true);
        let started = Instant::now();
        if let Err(why) = session(&shared, &cfg, &live, &log) {
            if why == CHANGED {
                (log)("multi: settings changed, reconnecting with them");
                backoff = 2;
            } else {
                (log)(&format!("multi: {why}"));
                shared.update(|s| {
                    s.connected = false;
                    s.error = why.clone();
                    s.players.clear();
                    s.role.clear();
                    s.note = format!("Multi: {why}");
                });
                shared.clear_peers();
                shared.set_world(None);
                shared.clear_remotes();
            }
        }
        // A session that lasted is not a failure loop: start the wait over.
        if started.elapsed() > Duration::from_secs(30) {
            backoff = 2;
        }
        let jitter = Duration::from_millis(u64::from((started.elapsed().subsec_nanos()) % 1000));
        let wait = Duration::from_secs(backoff) + jitter;
        (log)(&format!("multi: retrying in {} s", wait.as_secs()));
        shared.update(|s| s.connected = false);
        std::thread::sleep(wait);
        backoff = (backoff * 2).min(30);
    }
}

/// The node list, as the public service publishes it.
pub fn fetch_nodes(url: &str) -> Result<Vec<Node>, String> {
    let url = Url::parse(url)?;
    let text = netio::http_get(&url).map_err(|e| format!("the node list: {e}"))?;
    let parsed: NodesResponse =
        serde_json::from_str(&text).map_err(|e| format!("the node list is not JSON: {e}"))?;
    if !parsed.success {
        return Err("the node list says it failed".into());
    }
    let data = parsed.data.ok_or("the node list is empty")?;
    if data.nodes.is_empty() {
        return Err("no node is published".into());
    }
    Ok(data.nodes)
}

/// Every node worth dialling, best first: the configured one alone, else the
/// official nodes from the one that names this game and carries the fewest
/// players.  Order matters: a lobby lives on the node that made it.
pub fn pick_all<'a>(nodes: &'a [Node], cfg: &Config) -> Result<Vec<&'a Node>, String> {
    let usable: Vec<&Node> = nodes
        .iter()
        .filter(|n| n.accepts(&cfg.game_id) && n.takes_anonymous())
        .collect();
    if usable.is_empty() {
        return Err(format!("no node takes {} with an anonymous lobby", cfg.game_id));
    }
    if !cfg.node_id.is_empty() {
        let node = usable
            .into_iter()
            .find(|n| n.id.eq_ignore_ascii_case(&cfg.node_id))
            .ok_or_else(|| format!("node {} is not in the list", cfg.node_id))?;
        return Ok(vec![node]);
    }
    let mut ordered = usable;
    ordered.sort_by_key(|n| {
        (
            u8::from(n.trust != "official"),
            u8::from(!n.names_game(&cfg.game_id)),
            n.current_players,
            u8::from(!n.region.starts_with("eu")),
            n.id.clone(),
        )
    });
    Ok(ordered)
}

/// The node to use first, out of [`pick_all`].
pub fn pick<'a>(nodes: &'a [Node], cfg: &Config) -> Result<&'a Node, String> {
    let ordered = pick_all(nodes, cfg)?;
    Ok(ordered.into_iter().next().expect("pick_all offers at least one node"))
}

fn session(shared: &Shared, cfg: &Config, live: &Live, log: &Log) -> Result<(), String> {
    let nodes = fetch_nodes(&cfg.nodes_url)?;
    let version = live.version();
    let mut failure = String::new();
    for node in pick_all(&nodes, cfg)? {
        match attach(shared, cfg, log, node) {
            Ok(mut joined) => return relay(shared, cfg, live, log, &mut joined, version),
            Err(why) => {
                (log)(&format!("multi: {why}"));
                failure = why;
                // A lobby exists on the one node the game made it on: another
                // node not knowing the code is not a dead end, only a miss.
                // Creating one has nothing to look for anywhere else.
                if cfg.lobby_code.is_empty() {
                    break;
                }
            }
        }
    }
    if cfg.lobby_code.is_empty() {
        Err(failure)
    } else {
        Err(format!("no node knows lobby {} ({failure})", cfg.lobby_code))
    }
}

/// One node's socket, said hello to and in the lobby.
struct Joined {
    ws: Ws,
    lobby: String,
    code: String,
    players: Vec<String>,
    me: String,
    /// `"host"` when we created the lobby, `"client"` when we joined one:
    /// the host's game owns the world the others copy.
    role: String,
}

/// Dials one node, says who we are, and enters (or creates) the lobby.
fn attach(shared: &Shared, cfg: &Config, log: &Log, node: &Node) -> Result<Joined, String> {
    let name = if node.name.is_empty() { node.id.clone() } else { node.name.clone() };
    (log)(&format!("multi: node {name} ({})", node.id));
    shared.update(|s| {
        s.node = name.clone();
        s.error.clear();
    });

    let mut ws = Ws::connect(&Url::parse(&node.ws_url())?)?;
    ws.send_text(&proto::envelope(
        "hello",
        json!({
            "version": proto::PROTOCOL,
            "build": crate::VERSION,
            "game_id": cfg.game_id,
            "client_kind": "modded",
            "modded_client": true,
        }),
    ))?;
    let ack = wait_for(&mut ws, "hello_ack", Duration::from_secs(10))?;
    let answered = ack.text("node_id");
    if !answered.is_empty() && answered != node.id {
        return Err(format!("the node answered as {answered}, not {}", node.id));
    }

    let (lobby, code, players, me, created) = enter_lobby(&mut ws, cfg)?;
    let role = if created { "host" } else { "client" };
    if !code.is_empty() {
        (log)(&format!("multi: {role} of lobby {code} ({} players)", players.len().max(1)));
    } else {
        (log)(&format!("multi: {role} of {lobby} ({} players)", players.len()));
    }
    Ok(Joined { ws, lobby, code, players, me, role: role.into() })
}

/// Our state out, theirs in, until the socket dies or the settings change.
fn relay(
    shared: &Shared,
    cfg: &Config,
    live: &Live,
    log: &Log,
    joined: &mut Joined,
    version: u64,
) -> Result<(), String> {
    let Joined { ws, lobby, code, players, me, role } = joined;
    let (lobby_id, code, me, role) = (lobby.as_str(), code.as_str(), me.as_str(), role.as_str());
    shared.update(|s| {
        s.connected = true;
        s.lobby = lobby_id.to_string();
        s.code = code.to_string();
        s.players = players.clone();
        s.role = role.to_string();
        s.error.clear();
        s.note = if code.is_empty() {
            "Multi: connected".to_string()
        } else {
            format!("Multi: lobby {code}")
        };
        s.since = Some(Instant::now());
    });

    let period = Duration::from_millis(1000 / cfg.sync_hz.clamp(1, 30) as u64);
    let ent_period = Duration::from_millis(1000 / cfg.ent_hz.clamp(1, 10) as u64);
    let mut next_state = Instant::now();
    let mut next_entities = Instant::now();
    let mut next_ping = Instant::now();
    let mut ping_ms = 0u32;
    loop {
        if live.version() != version {
            return Err(CHANGED.to_string());
        }
        let now = Instant::now();
        if now >= next_state {
            next_state = now + period;
            if let Some(local) = shared.local() {
                let mut packet =
                    State::alive(me, local.p, local.h, local.hp, local.alive).owned_by(role);
                // A player in a car sends the car, not just where he is in it:
                // the other side then draws a car instead of a pedestrian
                // chasing one at walking speed.
                if let Some(ride) = local.vehicle {
                    packet = packet.with_ride(ride);
                }
                // The host's game owns the clock, the weather and the police;
                // the other clients copy them (see `game::follow`).
                if role == HOST
                    && let Some(world) = shared.local_world()
                {
                    packet = packet.with_world(world);
                }
                ws.send_text(&proto::envelope(
                    "relay",
                    json!({ "lobby_id": lobby_id, "data": packet.value() }),
                ))?;
            }
        }
        // The host's neighbourhood: the peds and the vehicles around it, on
        // their own packet, so a client can rebuild what it would not see.
        if cfg.entities && now >= next_entities {
            next_entities = now + ent_period;
            if role == HOST
                && let Some(list) = shared.local_remotes()
            {
                ws.send_text(&proto::envelope(
                    "relay",
                    json!({
                        "lobby_id": lobby_id,
                        "data": { "t": "e", "r": HOST, "e": list },
                    }),
                ))?;
            }
        }
        if now >= next_ping {
            next_ping = now + Duration::from_secs(20);
            ws.send_text(&proto::envelope(
                "ping",
                json!({ "ts": now_millis() }),
            ))?;
        }
        if let Some(event) = ws.next(Duration::from_millis(10))? {
            match event {
                Event::Closed => return Err("the node closed the connection".into()),
                Event::Text(text) => {
                    let changed = handle(shared, &text, players, &mut ping_ms, log)?;
                    if changed {
                        let list = players.clone();
                        shared.update(|s| {
                            s.players = list.clone();
                            s.ping_ms = ping_ms;
                        });
                    }
                }
            }
        }
    }
}

/// Joins the lobby named by `lobby_code`, or creates one and returns its code
/// and whether it was ours to create (the host).
fn enter_lobby(ws: &mut Ws, cfg: &Config) -> Result<(String, String, Vec<String>, String, bool), String> {
    let mut payload = json!({
        "game_id": cfg.game_id,
        "max_players": cfg.max_players,
    });
    if !cfg.name.is_empty() {
        payload["username"] = Value::String(cfg.name.clone());
    }

    if cfg.lobby_code.is_empty() {
        ws.send_text(&proto::envelope("create_lobby", payload))?;
        let created = wait_for(ws, "lobby_created", Duration::from_secs(10))?;
        let lobby_id = created.text("lobby_id");
        let code = created.text("code");
        let (players, me) = lobby_people(&created.payload);
        if lobby_id.is_empty() {
            return Err("the node created no lobby".into());
        }
        return Ok((lobby_id, code, players, me, true));
    }

    let mut join = payload;
    join["code"] = Value::String(cfg.lobby_code.clone());
    ws.send_text(&proto::envelope("join", join))?;
    let info = wait_for(ws, "lobby_info", Duration::from_secs(10))?;
    let lobby_id = info.text("lobby_id");
    let (players, me) = lobby_people(&info.payload);
    if lobby_id.is_empty() {
        return Err("the node joined us to no lobby".into());
    }
    Ok((lobby_id, cfg.lobby_code.clone(), players, me, false))
}

/// The players a lobby payload lists, and which of them is us.
fn lobby_people(payload: &Value) -> (Vec<String>, String) {
    let me_uid = payload.get("player_uid").and_then(Value::as_str).unwrap_or_default();
    let mut names = Vec::new();
    let mut me = String::new();
    if let Some(players) = payload.get("players").and_then(Value::as_array) {
        for player in players {
            let uid = player.get("player_uid").and_then(Value::as_str).unwrap_or_default();
            let name = player.get("username").and_then(Value::as_str).unwrap_or_default();
            let name = if name.is_empty() { short(uid) } else { name.to_string() };
            if !me_uid.is_empty() && uid == me_uid {
                me = name.clone();
            }
            names.push(name);
        }
    }
    if me.is_empty() {
        me = names.first().cloned().unwrap_or_default();
    }
    (names, me)
}

/// One message from the node. `Ok(true)` when the player list changed.
fn handle(
    shared: &Shared,
    text: &str,
    players: &mut Vec<String>,
    ping_ms: &mut u32,
    log: &Log,
) -> Result<bool, String> {
    let message = Message::parse(text)?;
    if let Some((code, why)) = message.error() {
        (log)(&format!("multi: node error {code}: {why}"));
        return Err(format!("{code}: {why}"));
    }
    match message.op.as_str() {
        "data_relay" => {
            let from = message.text("from");
            let data = message.payload.get("data").cloned().unwrap_or(Value::Null);
            // The host's neighbourhood is its own packet kind (`t` = "e").
            if data.get("t").and_then(Value::as_str) == Some("e") {
                let host = data.get("r").and_then(Value::as_str) == Some(HOST);
                if host
                    && let Some(list) = data.get("e")
                    && let Ok(list) = serde_json::from_value::<Vec<Seen>>(list.clone())
                {
                    shared.set_remotes(list);
                }
                return Ok(false);
            }
            let Ok(state) = serde_json::from_value::<State>(data) else { return Ok(false) };
            if !state.is_state() {
                if state.t == "bye" {
                    shared.drop_peer(&from);
                }
                return Ok(false);
            }
            // A host says what its game has; the others follow it.
            if state.from_host()
                && let Some(world) = state.world()
            {
                shared.set_world(Some(world));
            }
            let name = if state.n.is_empty() { short(&from) } else { state.n.clone() };
            shared.upsert_peer(
                &from,
                Peer {
                    name,
                    p: state.p,
                    h: state.h,
                    hp: state.hp,
                    alive: state.a,
                    seen: Instant::now(),
                    vehicle: state.v,
                },
            );
            Ok(false)
        }
        "player_joined" => {
            let player = message.payload.get("player").cloned().unwrap_or(Value::Null);
            let uid = player.get("player_uid").and_then(Value::as_str).unwrap_or_default();
            let name = player.get("username").and_then(Value::as_str).unwrap_or_default();
            let name = if name.is_empty() { short(uid) } else { name.to_string() };
            (log)(&format!("multi: {name} joined"));
            if !name.is_empty() && !players.contains(&name) {
                players.push(name);
            }
            Ok(true)
        }
        "player_left" => {
            let player = message.payload.get("player").cloned().unwrap_or(Value::Null);
            let uid = player.get("player_uid").and_then(Value::as_str).unwrap_or_default();
            let name = player.get("username").and_then(Value::as_str).unwrap_or_default();
            let name = if name.is_empty() { short(uid) } else { name.to_string() };
            (log)(&format!("multi: {name} left"));
            players.retain(|p| p != &name);
            shared.drop_peer(uid);
            Ok(true)
        }
        "lobby_info" => {
            let (people, _) = lobby_people(&message.payload);
            *players = people;
            Ok(true)
        }
        "kicked" => {
            let why = message.text("reason");
            Err(format!("kicked from the lobby: {why}"))
        }
        "pong" => {
            let sent = message.payload.get("ts").and_then(Value::as_u64).unwrap_or(0);
            if sent > 0 {
                *ping_ms = (now_millis().saturating_sub(sent)).min(u64::from(u32::MAX)) as u32;
            }
            Ok(true)
        }
        "notice" => {
            (log)(&format!("multi: notice {}: {}", message.text("code"), message.text("message")));
            Ok(false)
        }
        _ => Ok(false),
    }
}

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
            Some(Event::Closed) => return Err("the node closed the connection".into()),
            None => {}
        }
    }
    Err(format!("the node did not answer {op}"))
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The first characters of a player uid, for a name the node did not give.
fn short(uid: &str) -> String {
    let tail: String = uid.chars().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect();
    if tail.is_empty() { "player".into() } else { format!("player-{tail}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, trust: &str, players: u32, region: &str) -> Node {
        Node {
            id: id.into(),
            url: format!("wss://{id}.test"),
            games: vec!["gta-vi".into()],
            lobby_classes: vec!["crack".into()],
            trust: trust.into(),
            current_players: players,
            region: region.into(),
            ..Node::default()
        }
    }

    #[test]
    fn an_official_quiet_node_wins() {
        let nodes = vec![node("busy", "official", 40, "eu-fr"), node("quiet", "official", 0, "us")];
        let cfg = Config::default();
        assert_eq!(pick(&nodes, &cfg).unwrap().id, "quiet");
    }

    #[test]
    fn a_named_node_is_honoured() {
        let nodes = vec![node("a", "official", 0, "eu"), node("b", "official", 9, "eu")];
        let cfg = Config { node_id: "b".into(), ..Config::default() };
        assert_eq!(pick(&nodes, &cfg).unwrap().id, "b");
    }

    #[test]
    fn a_node_that_takes_no_anonymous_player_is_skipped() {
        let mut n = node("closed", "official", 0, "eu");
        n.lobby_classes.clear();
        let nodes = vec![n, node("open", "official", 50, "eu")];
        assert_eq!(pick(&nodes, &Config::default()).unwrap().id, "open");
    }

    #[test]
    fn the_node_that_names_the_game_wins_even_if_it_is_busier() {
        let mut generic = node("generic", "official", 0, "eu-fr");
        generic.games = vec!["generic".into()];
        let nodes = vec![generic, node("named", "official", 12, "eu-fr")];
        assert_eq!(pick(&nodes, &Config::default()).unwrap().id, "named");
    }

    #[test]
    fn every_usable_node_is_offered_as_a_place_to_look() {
        let nodes = vec![node("a", "official", 5, "eu"), node("b", "official", 1, "us")];
        let order: Vec<&str> = pick_all(&nodes, &Config::default())
            .unwrap()
            .into_iter()
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(order, vec!["b", "a"]);
    }

    #[test]
    fn an_error_message_is_an_error() {
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let shared = Shared::new();
        let err = handle(
            &shared,
            r#"{"v":1,"op":"error","payload":{"code":"lobby_full","message":"plein"}}"#,
            &mut players,
            &mut ping,
            &log,
        );
        assert_eq!(err.unwrap_err(), "lobby_full: plein");
    }

    #[test]
    fn a_state_relay_becomes_a_peer() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let text = r#"{"v":1,"op":"data_relay","payload":{"from":"anon_1","data":{"t":"s","n":"bob","p":[1.0,2.0,3.0],"h":0.5,"hp":200,"a":true}}}"#;
        handle(&shared, text, &mut players, &mut ping, &log).unwrap();
        let peers = shared.peers();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].1.name, "bob");
        assert_eq!(peers[0].1.p, [1.0, 2.0, 3.0]);
    }

    fn relay_of(from: &str, data: &str) -> String {
        format!(r#"{{"v":1,"op":"data_relay","payload":{{"from":"{from}","data":{data}}}}}"#)
    }

    #[test]
    fn the_hosts_world_is_taken_and_a_clients_is_not() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let host = relay_of(
            "anon_host",
            r#"{"t":"s","n":"bob","p":[1.0,2.0,3.0],"h":0.5,"hp":200,"a":true,
                "r":"host","w":{"tm":[21,40],"wt":305419896,"wl":3}}"#,
        );
        handle(&shared, &host, &mut players, &mut ping, &log).unwrap();
        let world = shared.world().expect("the host's world is kept");
        assert_eq!(world.tm, [21, 40]);
        assert_eq!(world.wt, 305_419_896);
        assert_eq!(world.wl, 3);

        let client = relay_of(
            "anon_client",
            r#"{"t":"s","n":"eve","p":[4.0,5.0,6.0],"h":0.0,"hp":200,"a":true,
                "r":"client","w":{"tm":[1,1],"wt":7,"wl":0}}"#,
        );
        handle(&shared, &client, &mut players, &mut ping, &log).unwrap();
        assert_eq!(shared.world().unwrap().tm, [21, 40]); // unchanged
        assert_eq!(shared.peers().len(), 2);
    }

    #[test]
    fn the_hosts_neighbourhood_is_taken_and_a_clients_is_not() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let host = relay_of(
            "anon_host",
            r#"{"t":"e","r":"host","e":[{"m":100,"p":[1,2,3],"h":0.5,"k":1}]}"#,
        );
        handle(&shared, &host, &mut players, &mut ping, &log).unwrap();
        let list = shared.remotes().expect("the host's neighbourhood is kept");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].m, 100);
        assert_eq!(list[0].k, 1);

        shared.clear_remotes();
        let client = relay_of(
            "anon_client",
            r#"{"t":"e","r":"client","e":[{"m":9,"p":[0,0,0],"h":0.0,"k":0}]}"#,
        );
        handle(&shared, &client, &mut players, &mut ping, &log).unwrap();
        assert!(shared.remotes().is_none());
    }
}

//! The connection: node list, lobby, and the relay loop.
//!
//! One thread owns the socket and does everything blocking; the script fiber
//! only reads and writes the [`Shared`] state. A disconnect is never fatal:
//! the loop backs off and dials again.

mod managed;
mod guest;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::Config;
use crate::entities::Seen;
use crate::live::Live;
use crate::netio::{self, Url};
use crate::proto::{self, Gun, Lobby, LobbiesResponse, Message, Node, NodesResponse, Shot, State};
use crate::share::{Command, Member, Peer, Room, Shared};
use crate::ws::{Event, Ws};

/// Where the net thread writes what happened.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// What a session returns when the settings file changed under it: not a
/// failure, and no line to log as one.
const CHANGED: &str = "settings changed";

/// The role of the player whose lobby it is.
const HOST: &str = "host";

/// What the Addons page chose, on top of the settings file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Target {
    /// Whatever `settings.ini` says: a code to join, a room, or create one.
    #[default]
    Auto,
    /// Create our own lobby: public (listed, no code) or private (with one).
    Create { public: bool, title: String, legacy: bool },
    /// Join a private lobby by its 6-character code.
    JoinCode(String),
    /// Join a listed lobby by its id, on the node that hosts it.
    JoinRoom { id: String, node: String },
    /// Stay out of every lobby.
    Idle,
}

/// The menu's wishes, kept across sessions: a rename drops the socket and
/// dials the same lobby again, so what was asked has to outlive the session.
#[derive(Debug, Default)]
struct Want {
    enabled: Option<bool>,
    name: Option<String>,
    target: Option<Target>,
    /// The target is a rejoin after a rename: a lobby that is gone stops it
    /// instead of (re)creating one.
    rejoin: bool,
    /// Stop dialling until the page says otherwise.
    idle: bool,
}

impl Want {
    /// The settings, with what the page changed on top.
    fn effective(&self, cfg: &Config) -> Config {
        let mut cfg = cfg.clone();
        if let Some(on) = self.enabled {
            cfg.enabled = on;
        }
        if let Some(name) = &self.name {
            cfg.name = name.clone();
        }
        cfg
    }

    /// One menu action.  Every change of lobby drops the session by bumping
    /// the shared epoch; the relay loop is what notices.
    fn apply(&mut self, command: Command, shared: &Shared, live: &Live, log: &Log) {
        match command {
            Command::Enabled(on) => {
                self.enabled = Some(on);
                let mut cfg = live.config();
                cfg.enabled = on;
                live.save(&cfg);
                shared.bump_epoch();
                (log)(&format!("multi: {}", if on { "switched on" } else { "switched off" }));
            }
            Command::Name(name) => {
                // Play under the new name, in the lobby we are in: a private
                // lobby is rejoined by its code, a public one by its id.
                let status = shared.status();
                self.name = Some(name.clone());
                // In a lobby: rejoin that one.  Out of every lobby: stay out,
                // renaming is not a reason to create one nobody asked for.
                self.target = if !status.code.is_empty() {
                    Some(Target::JoinCode(status.code.clone()))
                } else if !status.room.is_empty() {
                    Some(Target::JoinRoom { id: status.room.clone(), node: status.node_id.clone() })
                } else if self.idle {
                    Some(Target::Idle)
                } else {
                    None
                };
                self.rejoin = self.target.is_some();
                self.idle = false;
                let mut cfg = live.config();
                cfg.name = name.clone();
                live.save(&cfg);
                shared.bump_epoch();
                (log)(&format!("multi: renaming to {name}; rejoining the lobby"));
            }
            Command::Create { public, title, legacy } => {
                self.target = Some(Target::Create { public, title, legacy });
                self.rejoin = false;
                self.idle = false;
                shared.bump_epoch();
                (log)(&format!(
                    "multi: creating a {} lobby",
                    if public { "public" } else { "private" }
                ));
            }
            Command::JoinCode(code) => {
                self.target = Some(Target::JoinCode(code));
                self.rejoin = false;
                self.idle = false;
                shared.bump_epoch();
            }
            Command::JoinRoom { id, node } => {
                self.target = Some(Target::JoinRoom { id, node });
                self.rejoin = false;
                self.idle = false;
                shared.bump_epoch();
            }
            Command::Leave => {
                self.target = Some(Target::Idle);
                self.rejoin = false;
                self.idle = true;
                shared.bump_epoch();
            }
            Command::Refresh => shared.ask_lobbies(),
        }
    }
}

/// Connects, relays, and reconnects, for the life of the process.  The settings
/// are read again every round, so Kerosene's Multiplayer tab can switch the mod
/// off (nothing dialled, nothing drawn) or change the lobby under it; the
/// Addons page queues its wishes in [`Shared`] and they win over the file.
pub fn run(shared: Arc<Shared>, live: Arc<Live>, log: Log) -> ! {
    let listed = Arc::clone(&shared);
    let listing_live = Arc::clone(&live);
    let listing_log = Arc::clone(&log);
    let _ = std::thread::Builder::new()
        .name("multi-lobbies".into())
        .spawn(move || listing(listed, listing_live, listing_log));

    let mut want = Want::default();
    let mut backoff = 2u64;
    let mut stopped = String::new();
    loop {
        for command in shared.take_commands() {
            if command != Command::Refresh { stopped.clear(); }
            want.apply(command, &shared, &live, &log);
        }
        let cfg = want.effective(&live.config());
        if !cfg.enabled || want.idle {
            shared.update(|s| {
                s.enabled = cfg.enabled;
                s.connected = false;
                s.players.clear();
                s.controls = None;
                s.role.clear();
                // Nothing of the lobby we just left stays behind: a stale code
                // would make the next rename look like a rejoin of it.
                s.code.clear();
                s.room.clear();
                s.lobby.clear();
                s.error = stopped.clone();
                s.note = if !stopped.is_empty() {
                    format!("Multi: {stopped}")
                } else if cfg.enabled {
                    "Multi: out of the lobby (Addons > Kerosene Multi)".into()
                } else {
                    "Multi: off (Addons > Kerosene Multi)".into()
                };
            });
            shared.clear_peers();
            shared.set_world(None);
            shared.clear_remotes();
            backoff = 2;
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        shared.update(|s| s.enabled = true);
        let started = Instant::now();
        let target = want.target.clone().unwrap_or_default();
        let epoch = shared.epoch();
        if let Err(why) = session(&shared, &cfg, &target, &mut want, &live, &log, epoch) {
            if why == CHANGED {
                // The menu asked for another lobby (or the settings file
                // changed under us): drop this session and dial the next one
                // straight away, with no backoff and no wait in between.
                backoff = 2;
                shared.update(|s| s.connected = false);
                continue;
            } else {
                if why.starts_with("kicked from the lobby") || why.starts_with("lobby_banned:") {
                    want.target = Some(Target::Idle);
                    want.idle = true;
                    want.rejoin = false;
                    stopped = why.clone();
                    (log)(&format!("multi: {why}"));
                    shared.update(|s| s.connected = false);
                    continue;
                }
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
                // A rename keeps its lobby or stops: it never creates one in
                // its place, which is what the player asked not to happen.
                if want.rejoin && lobbies_gone(&why) {
                    want.rejoin = false;
                    want.idle = true;
                    shared.update(|s| {
                        s.error = "the lobby is gone; pick one from the lobby list".into();
                        s.note = "Multi: the lobby is gone".into();
                    });
                }
            }
        } else {
            want.rejoin = false;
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

fn session(
    shared: &Shared,
    cfg: &Config,
    target: &Target,
    want: &mut Want,
    live: &Live,
    log: &Log,
    epoch: u64,
) -> Result<(), String> {
    let nodes = fetch_nodes(&cfg.nodes_url)?;
    let version = live.version();
    let mut order = pick_all(&nodes, cfg)?;
    // A public lobby lives on the node the list named: try that one first.
    if let Target::JoinRoom { node, .. } = target {
        order.sort_by_key(|n| u8::from(n.id != *node));
    }
    let creates = matches!(target, Target::Create { .. })
        || (matches!(target, Target::Auto) && cfg.lobby_room.is_empty() && cfg.lobby_code.is_empty());
    let code = match target {
        Target::JoinCode(code) => Some(code.clone()),
        Target::Auto if cfg.lobby_room.is_empty() => Some(cfg.lobby_code.clone()).filter(|c| !c.is_empty()),
        _ => None,
    };
    let mut failure = String::new();
    for node in order {
        let key = if let Some(path) = live.settings_path()
            && Url::parse(&node.ws_url()).is_ok_and(|url| url.scheme == "wss")
        {
            match guest::key(path, &node.ws_url()) {
                Ok(key) => Some(key),
                Err(_) => {
                    (log)("multi: guest key unavailable, using a temporary identity");
                    None
                }
            }
        } else { None };
        match attach(shared, cfg, log, node, target, epoch, key.as_deref()) {
            Ok(mut joined) => {
                want.rejoin = false;
                let result = relay(shared, cfg, live, log, &mut joined, version, epoch);
                // Visibility changes invalidate the original code or public listing.
                // Never recreate a managed room on disconnect.
                let s = shared.status();
                if s.controls.is_some() && !matches!(&result, Err(e) if e == CHANGED) {
                    want.rejoin = true;
                    want.target = if !s.room.is_empty() {
                        Some(Target::JoinRoom { id: s.room, node: s.node_id })
                    } else if !s.code.is_empty() {
                        Some(Target::JoinCode(s.code))
                    } else {
                        want.idle = true;
                        Some(Target::Idle)
                    };
                }
                return result;
            }
            Err(why) => {
                (log)(&format!("multi: {why}"));
                if why.starts_with("lobby_banned:") { return Err(why); }
                failure = why;
                // A lobby exists on the one node it was made on: another node
                // not knowing it is not a dead end, only a miss.  Creating one
                // has nothing to look for anywhere else.
                if creates {
                    break;
                }
            }
        }
    }
    match code {
        Some(code) => Err(format!("no node knows lobby {code} ({failure})")),
        None => Err(failure),
    }
}

/// One node's socket, said hello to and in the lobby.
struct Joined {
    ws: Ws,
    lobby: String,
    code: String,
    players: Vec<Member>,
    me: String,
    /// `"host"` when we created the lobby, `"client"` when we joined one:
    /// the host's game owns the world the others copy.
    role: String,
    /// The public lobby's id, when this is one; empty for a private lobby.
    room: String,
    /// The node's id, which a public lobby is rejoined by.
    node_id: String,
    /// The name we are in the lobby under.
    name: String,
}

/// Dials one node, says who we are, and enters (or creates) the lobby.
fn attach(
    shared: &Shared,
    cfg: &Config,
    log: &Log,
    node: &Node,
    target: &Target,
    epoch: u64,
    guest_key: Option<&str>,
) -> Result<Joined, String> {
    let name = if node.name.is_empty() { node.id.clone() } else { node.name.clone() };
    (log)(&format!("multi: node {name} ({})", node.id));
    shared.update(|s| {
        s.node = name.clone();
        s.node_id = node.id.clone();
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
            "guest_key": guest_key,
            "chat_v1": true,
            "voice_v1": true,
            "lobby_controls": !matches!(target, Target::Create { legacy: true, .. }),
        }),
    ))?;
    let ack = wait_for(&mut ws, "hello_ack", Duration::from_secs(10))?;
    let answered = ack.text("node_id");
    if !answered.is_empty() && answered != node.id {
        return Err(format!("the node answered as {answered}, not {}", node.id));
    }

    // The menu changed its mind while we were shaking hands: drop this one.
    if epoch != shared.epoch() {
        return Err(CHANGED.into());
    }
    let controls = ack.payload["lobby_controls"] == true;
    let entered = enter_lobby(&mut ws, cfg, target, controls)?;
    let role = if entered.created { "host" } else { "client" };
    if !entered.code.is_empty() {
        (log)(&format!(
            "multi: {role} of lobby {} ({} players)",
            entered.code,
            entered.players.len().max(1)
        ));
    } else {
        (log)(&format!(
            "multi: {role} of {} ({} players)",
            entered.lobby,
            entered.players.len().max(1)
        ));
    }
    Ok(Joined {
        ws,
        lobby: entered.lobby,
        code: entered.code,
        players: entered.players,
        me: entered.me,
        role: role.into(),
        room: entered.room,
        node_id: node.id.clone(),
        name: entered.name,
    })
}

/// Our state out, theirs in, until the socket dies or the settings change.
fn relay(
    shared: &Shared,
    cfg: &Config,
    live: &Live,
    log: &Log,
    joined: &mut Joined,
    version: u64,
    epoch: u64,
) -> Result<(), String> {
    let Joined { ws, lobby, code, players, me, role, room, node_id, name } = joined;
    let (lobby_id, code, me, mut role) = (lobby.as_str(), code.as_str(), me.as_str(), role.as_str());
    let (room, node_id, name) = (room.as_str(), node_id.as_str(), name.as_str());
    struct Session<'a>(&'a Shared);
    impl Drop for Session<'_> {
        fn drop(&mut self) {
            self.0.chat.reset(false);
            self.0.voice.session(false);
        }
    }
    let _session = Session(shared);
    let mut routing = managed::Routing::joining(players, role == HOST);
    shared.clear_peers();
    shared.set_world(None);
    shared.clear_remotes();
    shared.chat.session(true, live.config().chat);
    shared.voice.session(true);
    // A round queued on the way out of a room must never reach the next one.
    shared.take_fired();
    shared.take_shots();
    let joined_at = Instant::now();
    shared.update(|s| {
        s.connected = true;
        s.node_notice = None;
        s.controls = None;
        s.lobby = lobby_id.to_string();
        s.code = code.to_string();
        s.room = room.to_string();
        s.node_id = node_id.to_string();
        s.name = name.to_string();
        s.players = players.clone();
        s.role = role.to_string();
        s.error.clear();
        s.note = if !code.is_empty() {
            format!("Multi: lobby {code}")
        } else if !room.is_empty() {
            "Multi: public lobby".to_string()
        } else {
            "Multi: connected".to_string()
        };
        s.since = Some(joined_at);
    });

    let period = Duration::from_millis(1000 / cfg.sync_hz.clamp(1, 30) as u64);
    let ent_period = Duration::from_millis(1000 / cfg.ent_hz.clamp(1, 10) as u64);
    let mut next_state = Instant::now();
    let mut next_look = next_state;
    let mut last_look = None;
    let mut next_entities = Instant::now();
    let mut next_ping = Instant::now();
    let mut ping_ms = 0u32;
    loop {
        if live.version() != version || shared.epoch() != epoch {
            return Err(CHANGED.to_string());
        }
        let now = Instant::now();
        for (since, action) in shared.take_admin() {
            if since != joined_at { continue; }
            if let Some(request) = routing.request(lobby_id, players, action) {
                ws.send_text(&request)?;
            } else {
                shared.update(|s| s.note = "Multi: lobby or player changed".into());
            }
        }
        if now >= next_state {
            next_state = now + period;
            if let Some(local) = shared.local() {
                let mut packet =
                    State::alive(me, local.p, local.h, local.hp, local.alive).owned_by(role);
                let look = local.look_since(joined_at);
                if look != last_look || now >= next_look {
                    packet.look = look;
                    last_look = look;
                    next_look = now + Duration::from_secs(2);
                }
                // A player in a car sends the car, not just where he is in it:
                // the other side then draws a car instead of a pedestrian
                // chasing one at walking speed.
                if let Some(ride) = local.vehicle {
                    packet = packet.with_ride(ride);
                }
                // What is in this player's hands, so the other side can put the
                // same gun in the puppet's: a player carrying a rifle reads as
                // one from across the street, not as a man with empty hands.
                packet = packet.with_gun(local.gun);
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
        if let Some(audio) = shared.voice.take() {
            if routing.voice_v1 {
                let mut frame=Vec::with_capacity(audio.len()+1);
                frame.push(0x05);
                frame.extend_from_slice(&audio);
                ws.send_binary(&frame)?;
            } else {
                use base64::{Engine as _, engine::general_purpose::STANDARD};
                let audio = STANDARD.encode(audio);
                ws.send_text(&proto::envelope("relay",
                    json!({"lobby_id":lobby_id,"data":{"t":"opus16","audio":audio}})))?;
            }
        }
        if let Some(text) = shared.chat.take() {
            let packet = if routing.chat_v1 {
                proto::envelope("chat", json!({"lobby_id":lobby_id,"text":text}))
            } else {
                proto::envelope("relay",json!({"lobby_id":lobby_id,"data":{"t":"chat","text":text}}))
            };
            ws.send_text(&packet)?;
        }
        // The rounds fired since the last pass, on their own messages: a burst
        // is faster than the state rate, and a bullet that waited for the next
        // packet would land after the player had moved.
        for shot in shared.take_fired() {
            ws.send_text(&proto::envelope(
                "relay",
                json!({ "lobby_id": lobby_id, "data": shot.value() }),
            ))?;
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
                Event::Binary(frame) => {
                    if routing.voice_v1 { managed::receive_voice(shared, &frame); }
                }
                Event::Text(text) => {
                    let mut msg = Message::parse(&text)?;
                    if msg.op == "lobby_state" {
                        if let Some(new_role) = routing.update(shared, lobby_id, players, &msg) {
                            role = new_role;
                            if routing.fetch_bans {
                                ws.send_text(&proto::envelope("list_bans",json!({"lobby_id":lobby_id})))?;
                                routing.fetch_bans = false;
                            }
                        }
                        continue;
                    }
                    if msg.op == "ban_list" || msg.op == "chat_message" {
                        routing.receive(shared, lobby_id, players, &msg);
                        continue;
                    }
                    if msg.op == "data_relay" {
                        match routing.route(&mut msg, players, lobby_id) {
                            None => continue,
                            Some(Some(out)) => ws.send_text(&out)?,
                            Some(None) => (),
                        }
                    }
                    let changed = dispatch(shared, msg, players, &mut ping_ms, log)?;
                    if changed {
                        shared.update(|s| {
                            s.players.clone_from(players);
                            s.ping_ms = ping_ms;
                        });
                    }
                }
            }
        }
    }
}

/// What a node answered to `create_lobby` or `join`.
struct Entered {
    lobby: String,
    code: String,
    /// A public lobby's id, which is how it is rejoined.
    room: String,
    players: Vec<Member>,
    me: String,
    created: bool,
    /// The name the lobby lists us under (the node may have made one up).
    name: String,
}

/// Joins the lobby the target names, or creates one, and says what the node
/// answered.
fn enter_lobby(ws: &mut Ws, cfg: &Config, target: &Target, controls: bool) -> Result<Entered, String> {
    let mut payload = json!({
        "game_id": cfg.game_id,
        "max_players": cfg.max_players,
    });
    if !cfg.name.is_empty() {
        payload["username"] = Value::String(cfg.name.clone());
    }

    match target {
        Target::Idle => Err(CHANGED.into()),
        Target::JoinCode(code) => {
            payload["code"] = Value::String(code.clone());
            join_lobby(ws, payload, code)
        }
        Target::JoinRoom { id, .. } => {
            payload["room_id"] = Value::String(id.clone());
            join_lobby(ws, payload, "")
        }
        Target::Create { public, title, .. } => {
            if controls && !title.is_empty() {
                payload["name"] = json!(title);
            }
            create_lobby(ws, payload, *public, controls)
        }
        // The settings file decides: a room to rejoin, a code to join, or a
        // lobby of ours to create.
        Target::Auto => {
            if !cfg.lobby_room.is_empty() {
                payload["room_id"] = Value::String(cfg.lobby_room.clone());
                join_lobby(ws, payload, "")
            } else if !cfg.lobby_code.is_empty() {
                payload["code"] = Value::String(cfg.lobby_code.clone());
                join_lobby(ws, payload, &cfg.lobby_code)
            } else {
                create_lobby(ws, payload, cfg.lobby_public, controls)
            }
        }
    }
}

fn create_lobby(ws: &mut Ws, mut payload: Value, public: bool, controls: bool) -> Result<Entered, String> {
    if controls { payload["mode"] = json!("host"); payload["share_code"] = json!(true); }
    // `public` is what makes the service list it; without it the node makes a
    // private lobby and hands back a 6-character code.
    if public {
        payload["public"] = Value::Bool(true);
    }
    ws.send_text(&proto::envelope("create_lobby", payload))?;
    let created = wait_for(ws, "lobby_created", Duration::from_secs(10))?;
    let lobby = created.text("lobby_id");
    if lobby.is_empty() {
        return Err("the node created no lobby".into());
    }
    let entered = answered(&created.payload, lobby, created.text("code"), true);
    Ok(entered)
}

fn join_lobby(ws: &mut Ws, payload: Value, code: &str) -> Result<Entered, String> {
    ws.send_text(&proto::envelope("join", payload))?;
    let info = wait_for(ws, "lobby_info", Duration::from_secs(10))?;
    let lobby = info.text("lobby_id");
    if lobby.is_empty() {
        return Err("the node joined us to no lobby".into());
    }
    let echoed = info.text("code");
    let code = if echoed.is_empty() { code.to_string() } else { echoed };
    Ok(answered(&info.payload, lobby, code, false))
}

fn answered(payload: &Value, lobby: String, code: String, created: bool) -> Entered {
    let (players, me) = lobby_people(payload);
    // A public lobby carries no code: its own id is what brings us back to it.
    let room = if code.is_empty() && (lobby.starts_with("public::") || lobby.starts_with("private::")) {
        lobby.clone()
    } else {
        String::new()
    };
    Entered { lobby, code, room, players, me: me.clone(), created, name: me }
}

// ---- The public lobby list ------------------------------------------------
//
// MAIN publishes it, not a node: `GET <main>/v1/online/lobbies?game_id=…`.  A
// private lobby is never in it; a `"public": true` one is, and is joined by its
// `lobby_id` on the node the list names.

/// The list's URL, taken from the node list's URL (same host, no file name).
pub fn lobbies_url(nodes_url: &str, game_id: &str) -> String {
    let base = nodes_url
        .strip_suffix("/nodes.json")
        .unwrap_or_else(|| nodes_url.trim_end_matches('/'));
    format!("{base}/v1/online/lobbies?game_id={game_id}&lobby_controls=true")
}

pub fn fetch_lobbies(url: &str) -> Result<Vec<Room>, String> {
    let url = Url::parse(url)?;
    let text = netio::http_get(&url).map_err(|e| format!("the lobby list: {e}"))?;
    let parsed: LobbiesResponse = serde_json::from_str(&text)
        .map_err(|e| format!("the lobby list is not JSON: {e}"))?;
    if !parsed.success {
        return Err("the lobby list says it failed".into());
    }
    let data = parsed.data.ok_or("the lobby list is empty")?;
    Ok(data.lobbies.into_iter().map(as_room).collect())
}

fn as_room(lobby: Lobby) -> Room {
    Room {
        id: lobby.lobby_id,
        mode: lobby.mode.unwrap_or_default(),
        title: lobby.name.unwrap_or_default(),
        node: lobby.node_id,
        class: lobby.class,
        status: lobby.status,
        players: lobby.players,
        max: lobby.max_players,
        full: lobby.full,
        region: lobby.region,
    }
}

/// Keeps the list warm while the page shows it, and only then: MAIN publishes
/// it with a 30 s ttl, so a fetch every few seconds is enough.
fn listing(shared: Arc<Shared>, live: Arc<Live>, log: Log) -> ! {
    loop {
        if shared.lobbies_asked() {
            let fresh = shared.rooms().at.is_none_or(|at| at.elapsed() > Duration::from_secs(3));
            if fresh {
                let cfg = live.config();
                let url = lobbies_url(&cfg.nodes_url, &cfg.game_id);
                match fetch_lobbies(&url) {
                    Ok(list) => shared.set_rooms(list, String::new()),
                    Err(why) => {
                        (log)(&format!("multi: {why}"));
                        let old = shared.rooms().list;
                        shared.set_rooms(old, why);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The service no longer has that lobby: a rejoin after a rename stops here
/// rather than making a new one in its place.
fn lobbies_gone(why: &str) -> bool {
    why.contains("lobby_not_found") || why.starts_with("no node knows lobby")
}

// The node can send a nested player on join and a bare UID on leave.
fn member(payload: &Value) -> Option<Member> {
    let player = payload.get("player").unwrap_or(payload);
    let uid = player["player_uid"].as_str().or_else(|| player.as_str())
        .or_else(|| payload["player_uid"].as_str()).or_else(|| player["uid"].as_str())
        .unwrap_or_default();
    let name = player["username"].as_str().unwrap_or_default();
    if uid.is_empty() && name.is_empty() {
        return None;
    }
    let name = if name.is_empty() { short(uid) } else { name.to_owned() };
    Some(Member { uid: uid.to_owned(), name, local: false })
}

fn record(players: &mut Vec<Member>, player: Member) {
    if let Some(old) = players.iter_mut().find(|p| {
        if player.uid.is_empty() { p.uid.is_empty() && p.name == player.name }
        else { p.uid == player.uid }
    }) {
        old.name = player.name;
        old.local |= player.local;
    } else {
        players.push(player);
    }
}

fn lobby_people(payload: &Value) -> (Vec<Member>, String) {
    let me = payload["player_uid"].as_str().unwrap_or_default();
    let mut people = Vec::new();
    if let Some(players) = payload["players"].as_array() {
        for mut p in players.iter().filter_map(member) {
            p.local = !me.is_empty() && p.uid == me;
            record(&mut people, p);
        }
    }
    if !people.iter().any(|p| p.local) {
        if !me.is_empty() {
            people.push(Member { uid: me.into(), name: short(me), local: true });
        } else if let Some(first) = people.first_mut() {
            first.local = true;
        }
    }
    let name = people.iter().find(|p| p.local).map(|p| p.name.clone()).unwrap_or_default();
    (people, name)
}

/// One message from the node. `Ok(true)` when the player list changed.
#[cfg(test)]
fn handle(
    shared: &Shared,
    text: &str,
    players: &mut Vec<Member>,
    ping_ms: &mut u32,
    log: &Log,
) -> Result<bool, String> {
    dispatch(shared, Message::parse(text)?, players, ping_ms, log)
}

fn dispatch(shared: &Shared, message: Message, players: &mut Vec<Member>, ping_ms: &mut u32, log: &Log) -> Result<bool, String> {
    if let Some((code, why)) = message.error() {
        (log)(&format!("multi: node error {code}: {why}"));
        if matches!(code, "chat_banned" | "chat_unavailable" | "bad_chat" | "chat_rate" | "use_chat") {
            shared.update(|s| s.note = format!("Multi: chat refused ({code})"));
            return Ok(false);
        }
        if matches!(code, "voice_unavailable" | "not_owner" | "not_host" | "bad_update" | "bad_target" | "ban_limit") {
            shared.update(|s| s.note = format!("Multi: lobby action refused ({code})"));
            return Ok(false);
        }
        return Err(format!("{code}: {why}"));
    }
    match message.op.as_str() {
        "node_status" => {
            use crate::share::NodeAction;
            let action = match message.payload["status"].as_str() {
                Some("restarting") => NodeAction::Restart,
                Some("stopping") => NodeAction::Stop,
                _ => return Ok(false),
            };
            let Some(left @ 1..=120) = message.payload["seconds_remaining"].as_u64() else {
                return Ok(false);
            };
            let node = message.text("node_id");
            shared.update(|s| {
                if !s.connected || node.is_empty() || s.node_id != node { return; }
                let first = s.countdown().is_none_or(|(previous, _)| previous != action);
                s.node_notice = Some((action, left as u8, Instant::now()));
                // Kerosene toasts only once. The HUD consumes the live countdown.
                if first {
                    s.note = format!("Multi: node {} in {left}s", action.label());
                }
            });
            Ok(false)
        }
        "data_relay" => {
            let from = message.text("from");
            let data = message.payload.get("data").cloned().unwrap_or(Value::Null);
            if data["t"] == "opus16" {
                if let Some(audio) = data["audio"].as_str()
                    && let Some((name, distance)) = shared.voice_source(&from)
                {
                    shared.voice.receive_at(&from, &name, audio, distance);
                }
                return Ok(false);
            }
            if data["t"] == "chat" {
                if let Some(text) = data["text"].as_str()
                    && let Some(name) = shared.peer_name(&from)
                {
                    shared.chat.receive(&from, &name, text);
                }
                return Ok(false);
            }
            // A round another player fired: the fiber fires it in this world,
            // so the bullet, the impact and the damage are this game's own.
            if data.get("t").and_then(Value::as_str) == Some("f") {
                if let Ok(shot) = serde_json::from_value::<Shot>(data) {
                    shared.push_shot(&from, shot);
                }
                return Ok(false);
            }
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
                    let before = players.len();
                    players.retain(|p| p.local || from.is_empty() || p.uid != from);
                    return Ok(players.len() != before);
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
                    is_host: state.from_host(),
                    name,
                    p: state.p,
                    h: state.h,
                    hp: state.hp,
                    alive: state.a,
                    seen: Instant::now(),
                    look: state.look,
                    vehicle: state.ride(),
                    gun: state.g.unwrap_or_else(Gun::default),
                },
            );
            Ok(false)
        }
        "player_joined" => {
            let Some(p) = member(&message.payload) else { return Ok(false) };
            (log)(&format!("multi: {} joined", p.name));
            record(players, p);
            Ok(true)
        }
        "player_left" => {
            let Some(left) = member(&message.payload) else { return Ok(false) };
            let mut matches = players.iter().enumerate().filter(|(_, p)| {
                !p.local && if left.uid.is_empty() { p.name == left.name } else { p.uid == left.uid }
            });
            let Some((index, _)) = matches.next() else {
                if !left.uid.is_empty() { shared.drop_peer(&left.uid); }
                return Ok(false);
            };
            if matches.next().is_some() { return Ok(false); }
            let p = players.remove(index);
            shared.drop_peer(&p.uid);
            (log)(&format!("multi: {} left", p.name));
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
            Some(Event::Binary(_)) => continue,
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

    fn want_for(cfg: Config) -> (Shared, Live, Log) {
        let shared = Shared::new();
        let live = Live::new(std::path::PathBuf::new(), std::path::PathBuf::new(), cfg);
        let log: Log = Arc::new(|_| {});
        (shared, live, log)
    }

    #[test]
    fn the_menu_decides_what_the_next_session_does() {
        let (shared, live, log) = want_for(Config { enabled: true, ..Config::default() });
        let mut want = Want::default();
        let before = shared.epoch();
        want.apply(Command::Create { public: true, title: String::new(), legacy: false }, &shared, &live, &log);
        assert_eq!(want.target, Some(Target::Create { public: true, title: String::new(), legacy: false }));
        assert!(!want.idle);
        assert_ne!(shared.epoch(), before); // the session drops and dials again
        want.apply(
            Command::JoinRoom { id: "public::y".into(), node: "n2".into() },
            &shared,
            &live,
            &log,
        );
        assert_eq!(want.target, Some(Target::JoinRoom { id: "public::y".into(), node: "n2".into() }));
        want.apply(Command::Leave, &shared, &live, &log);
        assert!(want.idle);
        assert_eq!(want.target, Some(Target::Idle));
        // The menu's switch wins over the file it was started with.
        want.apply(Command::Enabled(false), &shared, &live, &log);
        assert!(!want.effective(&live.config()).enabled);
    }

    #[test]
    fn a_rename_rejoins_the_lobby_we_are_in_and_never_makes_one() {
        let (shared, live, log) = want_for(Config { enabled: true, ..Config::default() });
        let mut want = Want::default();

        // In a private lobby: the code is what brings us back.
        shared.update(|s| {
            s.code = "ABC234".into();
            s.node_id = "n1".into();
        });
        want.apply(Command::Name("moi".into()), &shared, &live, &log);
        assert_eq!(want.target, Some(Target::JoinCode("ABC234".into())));
        assert!(want.rejoin);
        let cfg = want.effective(&live.config());
        assert_eq!(cfg.name, "moi");
        assert!(cfg.enabled);

        // In a public one: its id, on the node that hosts it.
        let (shared, live, log) = want_for(Config::default());
        shared.update(|s| {
            s.room = "public::x".into();
            s.node_id = "n1".into();
        });
        let mut want = Want::default();
        want.apply(Command::Name("moi".into()), &shared, &live, &log);
        assert_eq!(
            want.target,
            Some(Target::JoinRoom { id: "public::x".into(), node: "n1".into() })
        );

        // In no lobby at all: nothing to rejoin, and nothing is created.
        let (shared, live, log) = want_for(Config::default());
        let mut want = Want::default();
        want.apply(Command::Name("moi".into()), &shared, &live, &log);
        assert_eq!(want.target, None);
        assert!(!want.rejoin);
    }

    #[test]
    fn the_lobby_list_lives_beside_the_node_list() {
        assert_eq!(
            lobbies_url("https://online-services.rocknite-studio.com/nodes.json", "america"),
            "https://online-services.rocknite-studio.com/v1/online/lobbies?game_id=america&lobby_controls=true"
        );
        assert_eq!(
            lobbies_url("https://example.test/base/", "america"),
            "https://example.test/base/v1/online/lobbies?game_id=america&lobby_controls=true"
        );
    }

    #[test]
    fn a_public_lobby_is_rejoined_by_its_id_and_a_private_one_by_its_code() {
        let payload = serde_json::json!({
            "lobby_id": "public::abc",
            "player_uid": "anon_1",
            "players": [{ "player_uid": "anon_1", "username": "moi" }]
        });
        let public = answered(&payload, "public::abc".into(), String::new(), true);
        assert_eq!(public.room, "public::abc");
        assert!(public.code.is_empty());
        assert!(public.created);
        assert_eq!(public.name, "moi");

        let mut private = payload.clone();
        private["lobby_id"] = "private::x".into();
        let private = answered(&private, "private::x".into(), "ABC234".into(), true);
        assert!(private.room.is_empty());
        assert_eq!(private.code, "ABC234");
    }

    #[test]
    fn a_lobby_the_service_lost_is_not_dialled_again() {
        assert!(lobbies_gone("lobby_not_found: Lobby introuvable"));
        assert!(lobbies_gone("no node knows lobby ABC234 (lobby_not_found: plein)"));
        assert!(!lobbies_gone("the node closed the connection"));
    }

    fn node(id: &str, trust: &str, players: u32, region: &str) -> Node {
        Node {
            id: id.into(),
            url: format!("wss://{id}.test"),
            games: vec![Config::default().game_id],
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
    fn roster_tracks_uids_through_churn_and_duplicate_names() {
        let shared = Shared::new();
        let log: Log = Arc::new(|_| {});
        let (mut roster, _) = lobby_people(&json!({
            "player_uid":"me", "players":[{"player_uid":"me","username":"Sam"}]
        }));
        let mut event = |op, payload| {
            let text = proto::envelope(op, payload);
            handle(&shared, &text, &mut roster, &mut 0, &log).unwrap();
            roster.len()
        };
        for uid in 1..=9 {
            let p = json!({"player":{"player_uid":uid.to_string(),"username":"Sam"}});
            event("player_joined", p.clone());
            assert_eq!(event("player_joined", p), uid + 1);
        }
        for uid in 1..=5 {
            assert_eq!(event("player_left", json!({"player_uid":uid.to_string()})), 10 - uid);
        }
        assert_eq!(event("player_left", json!({"player_uid":"1"})), 5);
        assert_eq!(event("player_left", json!({"username":"Sam"})), 5);
        assert_eq!(event("player_left", json!({"player":{"player_uid":"6"}})), 4);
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
    fn audio_requires_a_known_peer_and_explicit_opt_in() {
        let shared = Shared::new();
        shared.voice.session(true);
        let log: Log = Arc::new(|_| {});
        let send = |data: &str| {
            handle(&shared, &relay_of("u", data), &mut Vec::new(), &mut 0, &log).unwrap();
        };
        let frame = r#"{"t":"opus16","audio":"YQ=="}"#;
        send(frame);
        assert!(shared.voice.indicator().is_none());
        send(r#"{"t":"s","n":"Lou"}"#);
        send(frame);
        assert!(shared.voice.indicator().is_none());
        shared.voice.enable(true);
        send(frame);
        assert_eq!(shared.voice.indicator().as_deref(), Some("VOICE   Lou"));
        shared.voice.session(false);
        assert!(shared.voice.indicator().is_none());
    }

    #[test]
    fn countdown_is_node_only_expires_and_does_not_spam_chat_or_toasts() {
        let shared = Shared::new();
        shared.update(|s| { s.connected = true; s.node_id = "eu".into(); });
        shared.chat.reset(true);
        let log: Log = Arc::new(|_| {});
        let send = |id: &str, action: &str, left: u64| {
            let frame = proto::envelope("node_status", json!({
                "node_id": id, "status": action, "seconds_remaining": left
            }));
            handle(&shared, &frame, &mut Vec::new(), &mut 0, &log).unwrap();
        };
        send("other", "stopping", 4);
        send("eu", "unknown", 4);
        send("eu", "stopping", 121);
        assert!(shared.status().countdown().is_none());
        send("eu", "restarting", 10);
        let toast = shared.status().note;
        send("eu", "restarting", 9);
        assert_eq!(shared.status().note, toast);
        assert_eq!(shared.status().node_warning().as_deref(), Some("Node restarting in 9s"));
        send("eu", "stopping", 8);
        assert_eq!(shared.status().node_warning().as_deref(), Some("Node stopping in 8s"));
        assert!(shared.chat.lines(true).is_empty());
        shared.update(|s| s.node_notice.as_mut().unwrap().2 -= Duration::from_secs(4));
        assert!(shared.status().countdown().is_none());
    }

    #[test]
    fn chat_relay_uses_sender_identity() {
        let shared = Shared::new();
        shared.chat.reset(true);
        let log: Log = Arc::new(|_| {});
        for data in [r#"{"t":"s","n":"Lou"}"#, r#"{"t":"chat","n":"Fake","text":"hey"}"#] {
            handle(&shared, &relay_of("u", data), &mut Vec::new(), &mut 0, &log).unwrap();
        }
        assert_eq!(shared.chat.lines(false), vec!["Lou: hey"]);
    }

    #[test]
    fn relay_preserves_the_shooter_and_crosshair_hit_once() {
        let shared = Shared::new();
        let log: Log = Arc::new(|_| {});
        let shot = Shot::new(0x5875_B5DC, [2., 3., 1.], [6., 7., 8.], 18);
        let wire = relay_of("shooter", &shot.value().to_string());
        handle(&shared, &wire, &mut Vec::new(), &mut 0, &log).unwrap();
        assert_eq!(shared.take_shots(), vec![("shooter".into(), shot)]);
        assert!(shared.take_shots().is_empty());
    }

    #[test]
    fn each_player_keeps_their_look_between_updates() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let mut send = |uid: &str, data: &str| {
            handle(&shared, &relay_of(uid, data), &mut players, &mut ping, &log).unwrap();
        };
        send("p", r#"{"t":"s","look":{"model":"AB","outfit":"1111222233334444"}}"#);
        send("q", r#"{"t":"s","look":{"model":"10"}}"#);
        send("p", r#"{"t":"s","p":[5,1,2]}"#);
        let look = |id: &str| shared.peers().into_iter().find(|(uid, _)| uid == id).unwrap().1.look;
        assert_eq!(look("p").unwrap().model, 0xab);
        assert_eq!(look("p").unwrap().outfit.unwrap().0[0], 0x1111222233334444);
        assert_eq!(look("q").unwrap().model, 0x10);
        send("p", r#"{"t":"s","look":{"model":"CD"}}"#);
        assert!(look("p").unwrap().outfit.is_none());
        shared.drop_peer("p");
        send("p", r#"{"t":"s"}"#);
        assert!(look("p").is_none());
    }

    #[test]
    fn passenger_relay_then_exit_keeps_the_driver() {
        let shared = Shared::new();
        let mut players = Vec::new();
        let mut ping = 0;
        let log: Log = Arc::new(|_| {});
        let mut send = |uid: &str, data: &str| {
            handle(&shared, &relay_of(uid, data), &mut players, &mut ping, &log).unwrap();
        };
        send("p", r#"{"t":"s","n":"b","passenger":{"m":42,"id":"AB"}}"#);
        send("d", r#"{"t":"s","n":"a","v":{"m":42,"id":"AB"}}"#);
        let peers = shared.peers();
        let driver = peers[0].1.vehicle.unwrap();
        assert!(driver.carries(peers[1].1.vehicle.unwrap()));
        send("p", r#"{"t":"s","n":"b"}"#);
        let peers = shared.peers();
        assert_eq!(peers[0].1.vehicle, Some(driver));
        assert_eq!(peers[1].1.vehicle, None);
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
        let hosts: Vec<_> = shared.peers().into_iter()
            .filter(|(_, peer)| peer.is_host).map(|(uid, _)| uid).collect();
        assert_eq!(hosts, ["anon_host"]);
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

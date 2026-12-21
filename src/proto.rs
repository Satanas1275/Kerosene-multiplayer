//! The ROCKNITE ONLINE wire protocol, as `online-api.md` documents it.
//!
//! Everything with a node is one JSON envelope `{v, op, payload}`; the gameplay
//! payload inside `relay` is opaque to the node and ours to define.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PROTOCOL: i64 = 1;

/// A 64-bit model key on the wire.
///
/// A model key is a 64-bit hash, and a JSON number does not survive the lobby
/// relay: the node re-serialises the payload through a double, and doubles keep
/// 53 bits, so `0x4892BE1F9E76DE37` left one side and `0x4892BE1F9E76E1F0`
/// arrived at the other (measured with two probes and no game: the sender is
/// told the key by name, the receiver prints what it got).  A key that has
/// been rounded like that is not a model the game has, so `HAS_MODEL_LOADED`
/// never says yes and no car is ever made.  Written as hex text it crosses the
/// relay unchanged; a number is still read, so an older build is understood.
pub mod u64hex {
    use serde::de::{self, Visitor};
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S: Serializer>(key: &u64, out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(&format!("{key:016X}"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
        struct Key;

        impl Visitor<'_> for Key {
            type Value = u64;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a 16-digit hex model key, or a number")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<u64, E> {
                let text = text.trim();
                let digits = text
                    .strip_prefix("0x")
                    .or_else(|| text.strip_prefix("0X"))
                    .unwrap_or(text);
                u64::from_str_radix(digits, 16)
                    .map_err(|_| E::custom(format!("{text:?} is not a model key")))
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<u64, E> {
                Ok(value)
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<u64, E> {
                Ok(value as u64)
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<u64, E> {
                Ok(value as u64)
            }
        }

        input.deserialize_any(Key)
    }
}

/// `{"v":1,"op":…,"payload":…}`.
pub fn envelope(op: &str, payload: Value) -> String {
    json!({ "v": PROTOCOL, "op": op, "payload": payload }).to_string()
}

/// One message from a node.
#[derive(Debug, Clone, Deserialize)]
pub struct Message {
    #[serde(default)]
    pub v: i64,
    pub op: String,
    #[serde(default)]
    pub payload: Value,
}

impl Message {
    pub fn parse(text: &str) -> Result<Message, String> {
        serde_json::from_str(text).map_err(|e| format!("bad node message: {e}"))
    }

    /// `payload.<field>` as a string.
    pub fn text(&self, field: &str) -> String {
        self.payload
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    /// The error code a node used, if this message is one.
    pub fn error(&self) -> Option<(&str, &str)> {
        if self.op != "error" {
            return None;
        }
        Some((
            self.payload.get("code").and_then(Value::as_str).unwrap_or("error"),
            self.payload.get("message").and_then(Value::as_str).unwrap_or(""),
        ))
    }
}

// ---- nodes.json -----------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct NodesResponse {
    pub success: bool,
    #[serde(default)]
    pub data: Option<Nodes>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Nodes {
    #[serde(default)]
    pub generated_at: u64,
    #[serde(default)]
    pub ttl: u32,
    #[serde(default)]
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Node {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub games: Vec<String>,
    #[serde(default)]
    pub lobby_classes: Vec<String>,
    #[serde(default)]
    pub trust: String,
    #[serde(default)]
    pub max_players: u32,
    #[serde(default)]
    pub current_players: u32,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub ttl: u32,
}

impl Node {
    /// The node takes this game: either it names it, or it is a `generic` node.
    pub fn accepts(&self, game_id: &str) -> bool {
        self.names_game(game_id) || self.games.iter().any(|g| g == "generic")
    }

    /// The node lists this game by name, so it is the one that hosts its
    /// lobbies; a `generic` node only takes it for games it knows nothing of.
    pub fn names_game(&self, game_id: &str) -> bool {
        self.games.iter().any(|g| g == game_id)
    }

    /// The node hosts the anonymous lobby class we land in.
    pub fn takes_anonymous(&self) -> bool {
        self.lobby_classes.iter().any(|c| c == "crack")
    }

    /// `wss://host` becomes `wss://host/ws`; a node that names a path keeps it.
    pub fn ws_url(&self) -> String {
        let base = self.url.trim_end_matches('/');
        format!("{base}/ws")
    }
}

// ---- the lobby list -------------------------------------------------------

/// `GET <MAIN>/v1/online/lobbies?game_id=…`, which MAIN answers, not a node.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LobbiesResponse {
    pub success: bool,
    #[serde(default)]
    pub data: Option<Lobbies>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Lobbies {
    #[serde(default)]
    pub generated_at: u64,
    #[serde(default)]
    pub ttl: u32,
    #[serde(default)]
    pub lobbies: Vec<Lobby>,
}

/// One public lobby, as the list gives it: private lobbies never appear here.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Lobby {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// The lobby on **its** node; opaque, and what `join { room_id }` takes.
    pub lobby_id: String,
    /// The node that hosts it, and the one to dial.
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub game_id: String,
    /// `official`, `modded`, `community`, `crack` or `cheater`.
    #[serde(default)]
    pub class: String,
    /// `waiting`, `in_game`, `full` or `maintenance`.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub players: u32,
    #[serde(default)]
    pub max_players: u32,
    #[serde(default)]
    pub full: bool,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub version: u32,
}

// ---- our relay payload ----------------------------------------------------
//
// Small keys on purpose: this is the one thing we send ten times a second.
//   t  the kind ("s" = state, "bye" = leaving)
//   n  the player's name, as the lobby knows it
//   p  position [x, y, z]
//   h  heading, radians
//   hp health
//   a  alive
//   r  the player's role: "host" on the one whose lobby it is, else "client"
//   w  the host's world (clock, weather, wanted level): the host's packets only
//   v  the car the sender is sitting in, when it is in one
//   g  the gun in the sender's hands, and whether they are firing
//
// A shot does not ride along with the state: it is an event of its own (see
// [`Shot`]), sent the moment it happens.

/// The parts of the world one player owns and the others copy.  The host reads
/// them from its own game and sends them; every client applies them, so the
/// time of day, the sky and the police are the same on both sides.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct World {
    /// Hour and minute of the host's clock.
    #[serde(default)]
    pub tm: [i32; 2],
    /// The weather the host has, as the game's hash of its own name (`0`: none).
    #[serde(default)]
    pub wt: u32,
    /// The host's wanted level.
    #[serde(default)]
    pub wl: i32,
}

impl World {
    pub fn at(hour: i32, minute: i32, weather: u32, wanted: i32) -> World {
        World { tm: [hour.rem_euclid(24), minute.rem_euclid(60)], wt: weather, wl: wanted.max(0) }
    }
}

/// The gun a player has in hand, and what they are doing with it.  The other
/// clients give the same weapon to the player's puppet, so what is pointed at
/// them across the street is what is on the wire; the shots themselves are
/// [`Shot`] events, because a gun's cadence is faster than the state rate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gun {
    /// The weapon's hash (`GET_CURRENT_PED_WEAPON`); `0` when bare-handed.
    #[serde(default)]
    pub w: u32,
    /// Firing at this instant (`IS_PED_SHOOTING`).
    #[serde(default)]
    pub sg: bool,
}

/// One round, as its shooter's game computed it: from the muzzle to whatever
/// the crosshair was on.  Every other client fires that same round in its own
/// world, so the bullet, the impact, the sound and the damage are the game's
/// own rather than a drawing of somebody else's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Shot {
    /// The weapon's hash: what the round is fired from.
    #[serde(default)]
    pub w: u32,
    /// Where the round leaves the shooter, in world coordinates.
    #[serde(default)]
    pub o: [f32; 3],
    /// Where it lands: an entity, a wall, or a point far down the crosshair.
    #[serde(default)]
    pub p: [f32; 3],
    /// What the round takes off what it hits.
    #[serde(default)]
    pub dm: i32,
}

impl Shot {
    pub fn new(w: u32, o: [f32; 3], p: [f32; 3], dm: i32) -> Shot {
        Shot { w, o, p, dm: dm.max(0) }
    }

    /// This round as a relay payload: the round's own keys plus the `t` kind
    /// that says it is one (`"f"`, like the state's `"s"` and the
    /// neighbourhood's `"e"`).
    pub fn value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        value["t"] = Value::String("f".into());
        value
    }
}

/// The car a player is sitting in, as they last saw it: which car, where it is
/// and which way it points.  A player who takes a car is that car on the other
/// side's screen, not a pedestrian running after it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Ride {
    /// Opaque, scoped to a driver process and vehicle. Zero denotes a legacy car.
    #[serde(default, with = "u64hex")]
    pub id: u64,
    /// On the wire this is encoded by the enclosing State field.
    #[serde(skip)]
    pub passenger: bool,
    /// The game's model key of the vehicle (`GET_ENTITY_MODEL`).
    #[serde(default, with = "u64hex")]
    pub m: u64,
    /// The vehicle's own origin, on the ground.
    #[serde(default)]
    pub p: [f32; 3],
    /// Which way it points, in radians.
    #[serde(default)]
    pub h: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<crate::appearance::Appearance>,
    pub t: String,
    #[serde(default)]
    pub n: String,
    #[serde(default)]
    pub p: [f32; 3],
    #[serde(default)]
    pub h: f32,
    #[serde(default)]
    pub hp: i32,
    #[serde(default)]
    pub a: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub r: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<World>,
    /// The car this player is in, when it is in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<Ride>,
    /// Older clients must never interpret a passenger as another driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passenger: Option<Ride>,
    /// The gun in this player's hands, when they have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub g: Option<Gun>,
}

impl Ride {
    pub fn carries(&self, rider: Ride) -> bool {
        !self.passenger && rider.passenger && self.id != 0 && self.id == rider.id && self.m == rider.m
    }
}

impl State {
    pub fn alive(name: &str, p: [f32; 3], h: f32, hp: i32, alive: bool) -> State {
        State { t: "s".into(), n: name.into(), p, h, hp, a: alive, ..State::default() }
    }

    /// Says whose packet this is: `"host"` or `"client"`.
    pub fn owned_by(mut self, role: &str) -> State {
        self.r = role.to_string();
        self
    }

    /// Attaches the world this player owns; only a host has one.
    pub fn with_world(mut self, world: World) -> State {
        self.w = Some(world);
        self
    }

    /// Attaches the car this player is sitting in, when it is in one.
    pub fn with_ride(mut self, ride: Ride) -> State {
        self.v = (!ride.passenger).then_some(ride);
        self.passenger = ride.passenger.then_some(ride);
        self
    }

    /// Attaches the gun this player has in hand; an empty `Gun` is left out of
    /// the packet, since bare hands are the default anyway.
    pub fn with_gun(mut self, gun: Gun) -> State {
        if gun.w != 0 {
            self.g = Some(gun);
        }
        self
    }

    /// The car this player is sitting in, if any.
    pub fn ride(&self) -> Option<Ride> {
        self.passenger.map(|ride| Ride { passenger: true, ..ride }).or(self.v)
    }

    /// The gun this player has in hand; bare hands when the packet has none.
    pub fn gun(&self) -> Gun {
        self.g.unwrap_or_default()
    }

    /// The world this packet carries, if it carries one.  A world of nothing
    /// (midnight, no weather, no stars) is still the host's clock.
    pub fn world(&self) -> Option<World> {
        self.w
    }

    /// Whether the sender is the host of the lobby.
    pub fn from_host(&self) -> bool {
        self.r == "host"
    }

    pub fn bye(name: &str) -> State {
        State { t: "bye".into(), n: name.into(), ..State::default() }
    }

    pub fn is_state(&self) -> bool {
        self.t == "s"
    }

    pub fn value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// A player a lobby told us about.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Player {
    #[serde(default)]
    pub player_uid: String,
    #[serde(default)]
    pub username: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_names_the_socket_to_open() {
        let node = Node { url: "wss://node-eu-fr-1.rocknite-studio.com".into(), ..Node::default() };
        assert_eq!(node.ws_url(), "wss://node-eu-fr-1.rocknite-studio.com/ws");
        let node = Node { url: "wss://example.test/base/".into(), ..Node::default() };
        assert_eq!(node.ws_url(), "wss://example.test/base/ws");
    }

    #[test]
    fn generic_nodes_take_any_game() {
        let node = Node { games: vec!["generic".into()], ..Node::default() };
        assert!(node.accepts("gta-vi"));
        let node = Node { games: vec!["other".into()], ..Node::default() };
        assert!(!node.accepts("gta-vi"));
    }

    #[test]
    fn a_generic_node_does_not_name_the_game() {
        let node = Node { games: vec!["generic".into()], ..Node::default() };
        assert!(node.accepts("gta-vi"));
        assert!(!node.names_game("gta-vi"));
        let node = Node { games: vec!["generic".into(), "gta-vi".into()], ..Node::default() };
        assert!(node.names_game("gta-vi"));
    }

    #[test]
    fn the_nodes_list_of_the_service_parses() {
        let text = r#"{"success":true,"data":{"generated_at":1,"ttl":30,"nodes":[
            {"id":"rs-eu-fr-two","name":"ROCKNITE EU-FR 2","url":"wss://node-eu-fr-2.rocknite-studio.com",
             "region":"eu-fr","games":["generic","gta-vi"],"lobby_classes":["official","crack"],
             "trust":"official","max_players":64,"current_players":0,"version":24,"ttl":30}]}}"#;
        let parsed: NodesResponse = serde_json::from_str(text).unwrap();
        let nodes = parsed.data.unwrap();
        assert_eq!(nodes.nodes.len(), 1);
        assert!(nodes.nodes[0].accepts("gta-vi"));
        assert!(nodes.nodes[0].takes_anonymous());
    }

    #[test]
    fn a_model_key_crosses_the_relay_as_text() {
        // The relay rounds a big JSON number through a double; a hex string is
        // the same key on both sides.
        let car = Ride { m: 0x4892_BE1F_9E76_DE37, p: [1.0, 2.0, 3.0], h: 0.5, ..Ride::default() };
        let text = serde_json::to_string(&car).unwrap();
        assert!(text.contains("\"m\":\"4892BE1F9E76DE37\""), "{text}");
        let back: Ride = serde_json::from_str(&text).unwrap();
        assert_eq!(back.m, 0x4892_BE1F_9E76_DE37);
        // An older peer's number, and a 0x-prefixed one, are both understood.
        let old: Ride = serde_json::from_str(r#"{"m":4892,"p":[0.0,0.0,0.0],"h":0.0}"#).unwrap();
        assert_eq!(old.m, 4892);
        let hex: Ride =
            serde_json::from_str(r#"{"m":"0x4892BE1F9E76DE37","p":[0.0,0.0,0.0],"h":0.0}"#)
                .unwrap();
        assert_eq!(hex.m, 0x4892_BE1F_9E76_DE37);
    }

    #[test]
    fn a_packet_carries_the_car_the_player_is_in() {
        let car = Ride { m: 0x1234, p: [1.0, 2.0, 3.0], h: 0.5, ..Ride::default() };
        let s = State::alive("a", [1.0, 2.0, 3.0], 0.5, 200, true).with_ride(car);
        let back: State = serde_json::from_value(s.value()).unwrap();
        assert_eq!(back.ride(), Some(car));
        // On foot there is no car, and nothing is spent saying so.
        let foot = State::alive("a", [0.0; 3], 0.0, 200, true);
        assert!(!foot.value().as_object().unwrap().contains_key("v"));
    }

    #[test]
    fn passenger_references_only_the_original_car() {
        let car = Ride { id: u64::MAX, m: 42, ..Ride::default() };
        let passenger = Ride { passenger: true, p: [50.0; 3], ..car };
        let packet = State::alive("p", [0.0; 3], 0.0, 100, true).with_ride(passenger).value();
        assert!(packet.get("v").is_none());
        let rider = serde_json::from_value::<State>(packet).unwrap().ride().unwrap();
        assert_eq!(rider, passenger);
        assert!(car.carries(rider));
        assert!(!Ride { id: 2, ..car }.carries(rider));
        assert!(!Ride { m: 3, ..car }.carries(rider));
        assert!(!rider.carries(rider));
        assert!(!Ride { id: 0, ..car }.carries(Ride { id: 0, ..rider }));
    }

    #[test]
    fn the_public_lobby_list_parses() {
        let text = r#"{"success":true,"data":{"game_id":"america","node_id":null,
            "generated_at":1796813323,"ttl":30,"lobbies":[
            {"lobby_id":"public::1bb4","node_id":"rs-eu-fr-one","game_id":"america","class":"crack",
             "status":"waiting","players":1,"max_players":8,"full":false,"region":"eu-fr","version":1}]}}"#;
        let parsed: LobbiesResponse = serde_json::from_str(text).unwrap();
        let list = parsed.data.unwrap().lobbies;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].lobby_id, "public::1bb4");
        assert_eq!(list[0].node_id, "rs-eu-fr-one");
        assert_eq!((list[0].players, list[0].max_players), (1, 8));
        assert!(!list[0].full);
        // An empty list is a list, not an error.
        let parsed: LobbiesResponse =
            serde_json::from_str(r#"{"success":true,"data":{"lobbies":[]}}"#).unwrap();
        assert!(parsed.data.unwrap().lobbies.is_empty());
    }

    #[test]
    fn a_message_carries_its_error() {
        let m = Message::parse(r#"{"v":1,"op":"error","payload":{"code":"lobby_full","message":"plein"}}"#).unwrap();
        assert_eq!(m.error(), Some(("lobby_full", "plein")));
    }

    #[test]
    fn a_state_packet_survives_the_round_trip() {
        let s = State::alive("joueur-1", [1.5, -2.0, 3.25], 0.5, 100, true);
        let back: State = serde_json::from_value(s.value()).unwrap();
        assert!(back.is_state());
        assert_eq!(back.p, [1.5, -2.0, 3.25]);
        assert_eq!(back.h, 0.5);
        assert_eq!(back.hp, 100);
        assert!(back.a);
        assert!(!back.from_host()); // no role: an old client
        assert!(back.world().is_none());
    }

    #[test]
    fn the_hosts_world_survives_the_round_trip() {
        let world = World::at(21, 40, 0x1234_5678, 3);
        let s = State::alive("hote", [0.0; 3], 0.0, 200, true)
            .owned_by("host")
            .with_world(world);
        let back: State = serde_json::from_value(s.value()).unwrap();
        assert!(back.from_host());
        assert_eq!(back.world(), Some(world));
        assert_eq!(back.world().unwrap().tm, [21, 40]);
    }

    #[test]
    fn a_packet_without_a_world_says_so() {
        let s = State::alive("a", [0.0; 3], 0.0, 200, true).owned_by("client");
        assert!(s.world().is_none());
        // Midnight with a clear sky is still the host's clock: it is sent.
        let midnight = State::alive("h", [0.0; 3], 0.0, 200, true)
            .owned_by("host")
            .with_world(World::default());
        assert_eq!(midnight.world(), Some(World::default()));
        assert!(midnight.from_host());
    }

    #[test]
    fn a_packet_carries_the_gun_in_the_players_hands() {
        let gun = Gun { w: 0x5875_B5DC, sg: true };
        let s = State::alive("a", [0.0; 3], 0.0, 200, true).with_gun(gun);
        let back: State = serde_json::from_value(s.value()).unwrap();
        assert_eq!(back.gun(), gun);
        assert!(back.gun().sg);
        // Bare hands spend nothing saying so.
        let empty = State::alive("a", [0.0; 3], 0.0, 200, true).with_gun(Gun::default());
        assert!(!empty.value().as_object().unwrap().contains_key("g"));
        assert_eq!(empty.gun(), Gun::default());
    }

    #[test]
    fn a_shot_survives_the_round_trip() {
        let shot = Shot::new(0x5875_B5DC, [1.0, 2.0, 3.0], [4.0, 5.0, 6.0], 24);
        let text = serde_json::to_string(&shot).unwrap();
        // Four short keys: this is the one event a burst can send many of.
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 4);
        let back: Shot = serde_json::from_str(&text).unwrap();
        assert_eq!(back, shot);
        assert_eq!(Shot::new(1, [0.0; 3], [0.0; 3], -5).dm, 0);
    }

    #[test]
    fn the_clock_stays_inside_a_day() {
        assert_eq!(World::at(25, 70, 0, 0).tm, [1, 10]);
        assert_eq!(World::at(-1, -1, 0, -3), World::at(23, 59, 0, 0));
    }
}

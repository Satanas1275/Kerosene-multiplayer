//! The ROCKNITE ONLINE wire protocol, as `online-api.md` documents it.
//!
//! Everything with a node is one JSON envelope `{v, op, payload}`; the gameplay
//! payload inside `relay` is opaque to the node and ours to define.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PROTOCOL: i64 = 1;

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

// ---- our relay payload ----------------------------------------------------
//
// Small keys on purpose: this is the one thing we send ten times a second.
//   t  the kind ("s" = state, "bye" = leaving)
//   n  the player's name, as the lobby knows it
//   p  position [x, y, z]
//   h  heading, radians
//   hp health
//   a  alive

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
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
}

impl State {
    pub fn alive(name: &str, p: [f32; 3], h: f32, hp: i32, alive: bool) -> State {
        State { t: "s".into(), n: name.into(), p, h, hp, a: alive }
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
    }
}

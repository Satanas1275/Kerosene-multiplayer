//! `Multi/settings.ini`, next to the `.asi` (ViceHook's mods folder).
//!
//! A plain `key=value` file; `#` and `;` start a comment, `[sections]` are
//! accepted and ignored so the file reads like the other mods' settings.

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub voice: crate::voice::Mode,
    pub voice_input: String,
    pub voice_output: String,
    pub voice_key: String,
    pub voice_proximity: bool,
    pub chat: bool,
    pub discord_rpc: bool,
    /// Run at all: the switch Kerosene's Addons page turns.  Off until the
    /// player turns it on: a mod that dials out on its
    /// own the first time it is installed does not.
    pub enabled: bool,
    /// Where the node list comes from.
    pub nodes_url: String,
    /// The product the nodes must accept.
    pub game_id: String,
    /// The private lobby's 6-character code; empty creates a lobby and shows
    /// the code instead.
    pub lobby_code: String,
    /// Create a public lobby (listed for everyone, no code) instead of a
    /// private one.  The Addons page sets this when it creates one.
    pub lobby_public: bool,
    /// A public lobby to join, by the id the lobby list shows, and the node
    /// that hosts it.  Empty: none.
    pub lobby_room: String,
    pub lobby_node: String,
    /// A name to show the other players; empty lets the node invent one.
    pub name: String,
    /// Room size asked for when we create the lobby.
    pub max_players: u32,
    /// A node id to use instead of picking the quietest one that names the
    /// game.
    pub node_id: String,
    /// State packets per second (1..=30).
    pub sync_hz: u32,
    /// Fallback ped for remote players: a name or `0x…` key.
    pub ped_model: String,
    /// Draw the status line and the player list.
    pub hud: bool,
    /// The key held down to show the player list (a key name, see
    /// [`key_code`]).  Empty or `none`: no key.
    pub players_key: String,
    /// Replicate the host's pedestrians and vehicles: the host reads what is
    /// around it and the clients spawn puppets for it.
    pub entities: bool,
    /// How far around the host the replicated entities are, in metres.
    pub ent_radius: f32,
    /// Neighbourhood packets per second (1..=10).
    pub ent_hz: u32,
    /// Keep local ambient traffic alongside the host's for the entire session.
    pub local_population: bool,
    /// Request gait changes while following the host's pedestrian path.
    pub peds_walk: bool,
    /// Seat a visual driver in replicated cars without local navigation.
    pub drivers: bool,
    /// How a remote player's double is given legs while its peer moves.
    /// `0`: carried on the segment, no task (it slides).  `1`: a long walk
    /// task, kept alive by a placement that keeps tasks.  `2`: that, and the
    /// locomotion state forced as well.  `3`: the forced state alone.  `4`:
    /// the walk task alone, the ped put back only when it strays.  `5`: as
    /// `1`, without the velocity the placement is given.  `6`, `7`: as `1`,
    /// with other cells in the walk task.  `8`: the follow order Kerosene's
    /// bodyguards are given, after a hidden guide that goes ahead of the
    /// double, which is held on its path.  `9`: the same on its own legs, put
    /// back when it strays.  `10`: the double in the hidden guide's ped group,
    /// on its own legs.  `11`: automatic: `1`, or where the game refuses it the
    /// first of `15`, `13`, `3`, `12`, `9` that shows a walk, or `0` when none does.
    /// `12`: as `9`, pushed onto its path instead of put back.  `13`: the
    /// forced state, pushed onto its path instead of held on it.  `14`: as
    /// `12`, nudged only once its legs are up to its peer's speed.  `15`: as
    /// `14`, on one order at a sprint: its guide's distance sets its gait.
    /// `16`: as `15`, put into its run or sprint once as it sets off.
    ///
    /// `11`, the automatic way, is the default.
    pub gait: u8,
    /// Whether a player off the ground (flying in Kerosene's noclip, on a
    /// ladder, swimming) has its double placed where it is, frame by frame,
    /// instead of walked after it.
    pub in_air: bool,
    /// The legs test: a double of the mod's own walks, runs and sprints in
    /// front of the player, with no lobby, while the ways of giving it legs
    /// are tried in turn, after a probe of which movement orders the game
    /// takes.  `1`: the guided ways (`gait` 16, 15, 14) and the automatic way.
    /// `2`: those, then the forced state held, the guided ways of the first
    /// runs, the carried double and the walk orders.
    pub legs_test: u8,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            discord_rpc: true,
            chat: true,
            voice: Default::default(),
            voice_input: String::new(),
            voice_output: String::new(),
            voice_key: "n".into(),
            voice_proximity: false,
            enabled: false,
            // The service the game's own node list is published at.
            nodes_url: "https://online-services.rocknite-studio.com/nodes.json".into(),
            game_id: "america".into(),
            lobby_code: String::new(),
            lobby_public: false,
            lobby_room: String::new(),
            lobby_node: String::new(),
            name: String::new(),
            max_players: 8,
            node_id: String::new(),
            sync_hz: 20,
            ped_model: "player_story000_00".into(),
            hud: true,
            players_key: "alt".into(),
            entities: true,
            ent_radius: 80.0,
            ent_hz: 6,
            local_population: false,
            peds_walk: true,
            drivers: true,
            in_air: true,
            gait: crate::legs::AUTO,
            legs_test: 0,
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut cfg = Config::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().trim_matches('"').trim();
            match key.as_str() {
                "discord_rpc" => cfg.discord_rpc = matches!(value.to_ascii_lowercase().as_str(), "1" | "yes" | "on" | "true"),
                "chat" => cfg.chat = matches!(value.to_ascii_lowercase().as_str(), "1" | "yes" | "on" | "true"),
                "voice_proximity" => cfg.voice_proximity = matches!(value.to_ascii_lowercase().as_str(), "1" | "yes" | "on" | "true"),
                "voice_key" => cfg.voice_key = value.to_ascii_lowercase(),
                "voice_input" => cfg.voice_input = value.into(),
                "voice_output" => cfg.voice_output = value.into(),
                "voice" => cfg.voice = match value.to_ascii_lowercase().as_str() {
                    "1" | "yes" | "on" | "true" | "ptt" => crate::voice::Mode::Push,
                    "open" => crate::voice::Mode::Open,
                    _ => crate::voice::Mode::Off,
                },
                "enabled" | "on" => {
                    cfg.enabled = !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no")
                }
                "nodes_url" if !value.is_empty() => cfg.nodes_url = value.into(),
                "game_id" if !value.is_empty() => cfg.game_id = value.into(),
                "lobby_code" | "lobby" => cfg.lobby_code = value.to_ascii_uppercase(),
                "lobby_public" | "public_lobby" => {
                    cfg.lobby_public =
                        !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no")
                }
                "lobby_room" | "room_id" | "room" => cfg.lobby_room = value.into(),
                "lobby_node" | "room_node" => cfg.lobby_node = value.into(),
                "name" | "username" => cfg.name = value.chars().take(20).collect(),
                "max_players" => {
                    if let Ok(n) = value.parse::<u32>() {
                        cfg.max_players = n.clamp(1, 64);
                    }
                }
                "node" | "node_id" => cfg.node_id = value.into(),
                "sync_hz" => {
                    if let Ok(n) = value.parse::<u32>() {
                        cfg.sync_hz = n.clamp(1, 30);
                    }
                }
                "ped_model" if !value.is_empty() => cfg.ped_model = value.into(),
                "hud" => cfg.hud = !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no"),
                "players_key" | "list_key" | "scoreboard_key" => {
                    cfg.players_key = value.to_ascii_lowercase()
                }
                "entities" | "sync_entities" => {
                    cfg.entities = !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no")
                }
                "ent_radius" => {
                    if let Ok(n) = value.parse::<f32>() {
                        cfg.ent_radius = n.clamp(20.0, 300.0);
                    }
                }
                "ent_hz" => {
                    if let Ok(n) = value.parse::<u32>() {
                        cfg.ent_hz = n.clamp(1, 10);
                    }
                }
                "local_population" | "own_city" => {
                    cfg.local_population =
                        !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no")
                }
                "peds_walk" | "walk" => {
                    cfg.peds_walk = !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no")
                }
                "drivers" | "driver" => {
                    cfg.drivers = !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no")
                }
                "gait" | "puppet_gait" => {
                    if let Ok(n) = value.parse::<u8>() {
                        cfg.gait = if n <= crate::legs::LAST_GAIT { n } else { crate::legs::AUTO };
                    }
                }
                "in_air" | "aloft" => {
                    cfg.in_air = !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "no")
                }
                "legs_test" => {
                    if let Ok(n) = value.parse::<u8>() {
                        cfg.legs_test = n.min(2);
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    /// The file written on first run, with every setting and what it does.
    pub fn default_text() -> String {
        Config::default().to_text()
    }

    /// This configuration, written the way the file reads: every setting, with
    /// what it does.  The menu saves through this, so the file it leaves behind
    /// is the same one the mod documents.
    pub fn to_text(&self) -> String {
        let c = self;
        format!(
            "# Kerosene Multi - settings.  Kerosene's Addons page edits the first\n\
             # three of them live; the rest are read when the game starts.\n\
             \n\
             # Off until you turn it on: open Addons > Kerosene Multi.  0: nothing\n\
             # is sent and no ped is drawn.\n\
             # Show lobby type, player count and elapsed time on Discord.\n\
             discord_rpc={}\n\
             # Lobby text chat. Hold F6 for recent messages.\n\
             chat={}\n\
             # Voice: 0 off, 1 push-to-talk, open for open mic. Empty devices use system defaults.\n\
             # Local listening only. 0 hears everyone, 1 fades out between 5 and 35 metres.\n\
             voice_proximity={}\n\
             voice_input={}\n\
             voice_output={}\n\
             voice_key={}\n\
             voice={}\n\
             enabled={}\n\
             # Where the node list comes from (no account needed: players without\n\
             # one are placed in the `crack` lobby, which is what this mod uses).\n\
             nodes_url={}\n\
             # The product the nodes must accept.\n\
             game_id={}\n\
             # A private lobby's 6-character code.  Leave it empty to create one:\n\
             # the code is then shown on screen and in ViceHook.log.\n\
             lobby_code={}\n\
             # Create a public lobby (listed for everyone, no code) instead of\n\
             # a private one.  Set by the Addons page.\n\
             lobby_public={}\n\
             # A public lobby to join, by the id the lobby list shows, and the\n\
             # node that hosts it.  Empty: none.  Set by the Addons page.\n\
             lobby_room={}\n\
             lobby_node={}\n\
             # Shown to the other players (2-20 characters, A-Z a-z 0-9 _ . -).\n\
             # Empty: the node picks a name.\n\
             name={}\n\
             # Room size asked for when creating a lobby (1-64).\n\
             max_players={}\n\
             # Use this node id instead of the quietest node that lists the\n\
             # game by name.\n\
             node_id=\n\
             # Position updates per second (1-30).\n\
             sync_hz={}\n\
             # The ped remote players are drawn with (a model name or a 0x key).\n\
             # The default is the protagonist, so a remote player looks like Jason\n\
             # or Lucia; any name from Kerosene's ped list works too.\n\
             ped_model={}\n\
             # Lobby status. Ctrl+H on Kerosene 0.13.5+, F8 on older versions.\n\
             hud={}\n\
             # The key held down to show the player list: alt, tab, shift,\n\
             # ctrl, f1-f12, a letter, a digit, or 0x.. for any other virtual\n\
             # key.  Let go and it goes away.  0: no key.\n\
             players_key={}\n\
             # Replicate the host's pedestrians and vehicles: the host reads what\n\
             # is around it and the clients spawn puppets for them.  0: only the\n\
             # players and the world state cross over.\n\
             entities={}\n\
             # How far around the host that neighbourhood is, in metres (20-300).\n\
             ent_radius={}\n\
             # Neighbourhood packets per second (1-10).\n\
             ent_hz={}\n\
             # A client's own pedestrians and traffic: 1 keeps its own city (so\n\
             # the host's entities can be seen twice), 0 suppresses it for the\n\
             # whole client session, including gaps between snapshots.\n\
             local_population={}\n\
             # Enable pedestrian gait changes and visible vehicle drivers.\n\
             # The host supplies movement with either setting.\n\
             peds_walk={}\n\
             drivers={}\n\
             # A remote player's legs.  0: the double is carried and slides.\n\
             # 1: it is given a long walk task and placed without losing it.\n\
             # 2: the same, with the locomotion state forced too.  3: the\n\
             # forced state alone.  4: the walk task alone, put back when it\n\
             # strays.  5: as 1, without the push.  6: as 1, with the street\n\
             # walk's own task cells.  7: as 1, with the first patches' cells.\n\
             # 8: it follows a hidden guide that goes ahead of it, on the order\n\
             # Kerosene's bodyguards follow you on, and is held on its path.\n\
             # 9: the same on its own legs, put back when it strays.  10: it is\n\
             # in the hidden guide's ped group, on its own legs.  11: automatic:\n\
             # 1, or where the game refuses its walk order the first of 15, 13, 3,\n\
             # 12 and 9 that shows a walk (0 if none does).  12: as 9, pushed\n\
             # onto its path instead of put back.  13: the forced state, pushed\n\
             # onto its path instead of held on it.  14: as 12, nudged only\n\
             # once its legs are up to its peer's speed.  15: as 14, on one\n\
             # order at a sprint: its guide's distance sets its gait.  16: as\n\
             # 15, put into its run or sprint once as it sets off.\n\
             gait={}\n\
             # A player off the ground (flying in Kerosene's noclip, on a\n\
             # ladder, swimming) has its double placed where it is on every\n\
             # frame, and back on its legs when it lands.  0: it is walked\n\
             # after in the air too, as before.\n\
             in_air={}\n\
             # The legs test, for one player and no lobby: 1 first tries a few\n\
             # movement orders on two doubles of the mod's own (and one on a\n\
             # pedestrian), then makes them walk, run and sprint in front of\n\
             # you while gaits 16, 15, 14 and 11 are tried in turn, and writes\n\
             # what the engine makes of each to Multi\\legs-test.log.  2 adds\n\
             # gaits 12, 13, 3, 9, 0, 8, 10 and walk orders 1, 4, 5, 2, 6 after\n\
             # them.  Read when the game starts.\n\
             legs_test={}\n\
",
            u8::from(c.discord_rpc),
            u8::from(c.chat),
            u8::from(c.voice_proximity),
            c.voice_input,
            c.voice_output,
            c.voice_key,
            match c.voice {
                crate::voice::Mode::Off => "0",
                crate::voice::Mode::Push => "1",
                crate::voice::Mode::Open => "open",
            },
            if c.enabled { 1 } else { 0 },
            c.nodes_url,
            c.game_id,
            c.lobby_code,
            if c.lobby_public { 1 } else { 0 },
            c.lobby_room,
            c.lobby_node,
            c.name,
            c.max_players,
            c.sync_hz,
            c.ped_model,
            if c.hud { 1 } else { 0 },
            c.players_key,
            if c.entities { 1 } else { 0 },
            c.ent_radius,
            c.ent_hz,
            if c.local_population { 1 } else { 0 },
            if c.peds_walk { 1 } else { 0 },
            if c.drivers { 1 } else { 0 },
            c.gait,
            if c.in_air { 1 } else { 0 },
            c.legs_test,
        )
    }
}

/// The virtual-key code of a key name, for the keys a setting may name:
/// `alt`, `tab`, `shift`, `ctrl`, `f1`..`f24`, the arrows, a single letter or
/// digit, or `0x..` for any other key.  `0` means no key at all.
pub fn key_code(name: &str) -> u32 {
    let name = name.trim().to_ascii_lowercase();
    let named = match name.as_str() {
        "alt" | "menu" => 0x12,
        "shift" => 0x10,
        "ctrl" | "control" => 0x11,
        "tab" => 0x09,
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "backspace" => 0x08,
        "esc" | "escape" => 0x1B,
        "capslock" | "caps" => 0x14,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "pause" => 0x13,
        "numlock" => 0x90,
        _ => 0,
    };
    if named != 0 {
        return named;
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphabetic() {
            return c.to_ascii_uppercase() as u32;
        }
        if c.is_ascii_digit() && c != '0' {
            return c as u32;
        }
    }
    if let Some(function) = name.strip_prefix('f')
        && let Ok(n) = function.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return 0x70 + n - 1;
    }
    if let Some(hex) = name.strip_prefix("0x")
        && let Ok(code) = u32::from_str_radix(hex, 16)
        && (1..=0xFF).contains(&code)
    {
        return code;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_requires_explicit_open_and_preserves_devices() {
        use crate::voice::Mode;
        assert!(!Config::default().voice_proximity);
        assert!(Config::parse("voice_proximity=on").voice_proximity);
        assert_eq!(Config::parse("voice=1").voice, Mode::Push);
        assert_eq!(Config::parse("voice=2").voice, Mode::Off);
        let cfg = Config::parse("voice=open\nvoice_input=USB Microphone\nvoice_output=Écouteurs");
        assert_eq!(cfg.voice, Mode::Open);
        assert_eq!(Config::parse(&cfg.to_text()), cfg);
    }

    #[test]
    fn the_defaults_are_the_game_and_the_service() {
        let c = Config::default();
        assert_eq!(c.game_id, "america");
        assert_eq!(c.nodes_url, "https://online-services.rocknite-studio.com/nodes.json");
        assert_eq!(c.sync_hz, 20);
    }

    #[test]
    fn values_are_read_and_clamped() {
        let c = Config::parse(
            "[multi]\nnodes_url=https://example.test/nodes.json\ngame_id=america\nlobby_code=abc234\n\
             max_players=999\nsync_hz=0\nped_model=0x6B13B6B43F959856\nhud=off\nname=VeryLongName0123456789\n\
             lobby_public=1\nlobby_room=public::abc\nlobby_node=rs-eu-fr-one\n",
        );
        assert_eq!(c.nodes_url, "https://example.test/nodes.json");
        assert_eq!(c.lobby_code, "ABC234");
        assert_eq!(c.max_players, 64);
        assert_eq!(c.sync_hz, 1);
        assert_eq!(c.ped_model, "0x6B13B6B43F959856");
        assert!(!c.hud);
        assert!(!c.enabled); // no line for it: off
        assert_eq!(c.name.chars().count(), 20);
        assert!(c.lobby_public);
        assert_eq!(c.lobby_room, "public::abc");
        assert_eq!(c.lobby_node, "rs-eu-fr-one");
        assert!(!Config::parse("lobby_public=off\n").lobby_public);
    }

    #[test]
    fn the_multiplayer_tab_can_turn_the_mod_off() {
        assert!(!Config::parse("enabled=0\n").enabled);
        assert!(!Config::parse("enabled=off\n").enabled);
        assert!(Config::parse("enabled=1\n").enabled);
    }

    #[test]
    fn the_neighbourhood_is_read_and_clamped() {
        let c = Config::parse("entities=0\nent_radius=9999\nent_hz=0\n");
        assert!(!c.entities);
        assert_eq!(c.ent_radius, 300.0);
        assert_eq!(c.ent_hz, 1);
        let c = Config::parse("ent_radius=5\nent_hz=99\n");
        assert_eq!(c.ent_radius, 20.0);
        assert_eq!(c.ent_hz, 10);
        assert!(Config::default().entities);
        assert!(!Config::default().local_population); // the host's city, not two
        assert!(Config::parse("local_population=1\n").local_population);
        assert!(!Config::parse("local_population=off\n").local_population);
    }

    #[test]
    fn the_puppets_move_themselves_unless_told_otherwise() {
        let c = Config::default();
        assert!(c.peds_walk);
        assert!(c.drivers);
        let c = Config::parse("peds_walk=0\ndrivers=off\n");
        assert!(!c.peds_walk);
        assert!(!c.drivers);
        assert!(Config::parse("walk=1\ndriver=1\n").peds_walk);
        // A double placed for a player in the air: on unless switched off,
        // and kept as set when the settings are written again.
        assert!(Config::default().in_air);
        assert!(!Config::parse("in_air=0\n").in_air);
        assert!(!Config::parse("aloft=off\n").in_air);
        assert!(Config::parse("in_air=1\n").in_air);
        assert!(!Config::parse(&Config::parse("in_air=0\n").to_text()).in_air);
        assert!(Config::parse(&Config::default().to_text()).in_air);
        // A double is given legs the automatic way unless the file says otherwise.
        assert_eq!(Config::default().gait, crate::legs::AUTO);
        assert_eq!(Config::parse("gait=0\n").gait, 0);
        assert_eq!(Config::parse("gait=2\n").gait, 2);
        assert_eq!(Config::parse("puppet_gait=9\n").gait, 9);
        assert_eq!(Config::parse("gait=10\n").gait, 10);
        assert_eq!(Config::parse("gait=11\n").gait, 11);
        assert_eq!(Config::parse("gait=12\n").gait, 12);
        assert_eq!(Config::parse("gait=13\n").gait, 13);
        assert_eq!(Config::parse("gait=14\n").gait, 14);
        assert_eq!(Config::parse("gait=15\n").gait, 15);
        assert_eq!(Config::parse("gait=16\n").gait, 16);
        assert_eq!(Config::parse("gait=17\n").gait, 11);
        assert_eq!(Config::parse("gait=99\n").gait, 11);
        // The legs test is off unless the file turns it on.
        assert_eq!(Config::default().legs_test, 0);
        assert_eq!(Config::parse("legs_test=1\n").legs_test, 1);
        assert_eq!(Config::parse("legs_test=7\n").legs_test, 2);
        assert_eq!(Config::parse("legs_test=0\n").legs_test, 0);
        // What the Addons page writes back keeps both.
        let kept = Config::parse(&Config::parse("gait=4\nlegs_test=2\n").to_text());
        assert_eq!((kept.gait, kept.legs_test), (4, 2));
        assert_eq!(Config::parse("gait=walk\n").gait, crate::legs::AUTO);
    }

    #[test]
    fn a_key_name_becomes_a_virtual_key() {
        assert_eq!(key_code("alt"), 0x12);
        assert_eq!(key_code(" ALT "), 0x12);
        assert_eq!(key_code("menu"), 0x12);
        assert_eq!(key_code("tab"), 0x09);
        assert_eq!(key_code("f8"), 0x77);
        assert_eq!(key_code("f12"), 0x7B);
        assert_eq!(key_code("p"), 0x50);
        assert_eq!(key_code("7"), 0x37);
        assert_eq!(key_code("0x4B"), 0x4B);
        assert_eq!(key_code("nonesuch"), 0);
        assert_eq!(key_code(""), 0);
        assert_eq!(Config::default().players_key, "alt");
        assert_eq!(Config::parse("players_key=TAB\n").players_key, "tab");
    }

    #[test]
    fn the_written_file_reads_back_as_the_defaults() {
        assert_eq!(Config::parse(&Config::default_text()), Config::default());
    }

    #[test]
    fn a_saved_file_keeps_the_switch_the_name_and_the_public_room() {
        let cfg = Config {
            enabled: true,
            name: "moi".into(),
            lobby_public: true,
            lobby_room: "public::x".into(),
            lobby_node: "n1".into(),
            ..Config::default()
        };
        assert_eq!(Config::parse(&cfg.to_text()), cfg);
    }
}

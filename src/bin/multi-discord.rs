//! Companion for Wine installations with Discord running on Linux.
use kerosene_multi::discord::{self, Lobby};
use std::{path::Path, time::Duration};
fn read(room: &Path) -> Option<Lobby> {
    if room.metadata().ok()?.modified().ok()?.elapsed().ok()? > Duration::from_secs(5) {
        return None;
    }
    let s = std::fs::read_to_string(room).ok()?;
    let field = |key: &str| s.lines().find_map(|l| l.strip_prefix(key));
    if field("state=")? != "connected" || field("discord_rpc=")? != "1" {
        return None;
    }
    Some(Lobby {
        public: !field("room=")?.is_empty(),
        host: field("role=")? == "host",
        count: field("lobby_size=")?.parse().ok()?,
    })
}
fn main() {
    let path = std::env::args_os()
        .nth(1)
        .expect("usage: multi-discord /path/to/Multi/status.ini");
    discord::run(|| read(Path::new(&path)))
}

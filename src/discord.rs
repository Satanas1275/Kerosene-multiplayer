//! Discord IPC. No lobby identifiers, usernames, join secrets or accounts.
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const APP: &str = "1584092694882418691";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lobby {
    pub public: bool,
    pub host: bool,
    pub count: usize,
}

fn activity(room: Lobby, start: u64) -> Value {
    let kind = if room.public { "public" } else { "private" };
    let action = if room.host { "Hosting" } else { "In" };
    let players = if room.count == 1 { "player" } else { "players" };
    json!({"details":format!("{action} a {kind} lobby"),
        "state":format!("{} {players}",room.count),
        "timestamps":{"start":start},
        "assets":{"large_image":"https://cdn.discordapp.com/app-icons/1584092694882418691/2da44f5503e37c2fe6794bfa09c77457.png","large_text":"Kerosene Multiplayer"}})
}

fn send(w: &mut impl Write, op: u32, body: &[u8]) -> io::Result<()> {
    let mut packet = Vec::with_capacity(body.len() + 8);
    packet.extend(op.to_le_bytes());
    packet.extend((body.len() as u32).to_le_bytes());
    packet.extend(body);
    w.write_all(&packet)
}

fn exchange(io: &mut (impl Read + Write), op: u32, body: Value) -> io::Result<()> {
    send(io, op, body.to_string().as_bytes())?;
    for _ in 0..8 {
        let mut h = [0; 8];
        io.read_exact(&mut h)?;
        let len = u32::from_le_bytes(h[4..].try_into().unwrap()) as usize;
        if len > 65536 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut buf = vec![0; len];
        io.read_exact(&mut buf)?;
        match u32::from_le_bytes(h[..4].try_into().unwrap()) {
            3 => send(io, 4, &buf)?,
            1 => {
                let reply: Value = serde_json::from_slice(&buf)?;
                if reply["evt"] == "ERROR" {
                    return Err(io::Error::other("Discord rejected activity"));
                }
                if (op == 0 && reply["evt"] == "READY")
                    || (op == 1 && reply["nonce"] == body["nonce"])
                {
                    return Ok(());
                }
            }
            _ => return Err(io::ErrorKind::ConnectionAborted.into()),
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

#[cfg(windows)]
fn connect() -> Option<std::fs::File> {
    (0..10).find_map(|i| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\?\pipe\discord-ipc-{i}"))
            .ok()
    })
}

#[cfg(unix)]
fn connect() -> Option<std::os::unix::net::UnixStream> {
    let dir = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    for base in [
        dir.clone(),
        dir.join("app/com.discordapp.Discord"),
        dir.join("snap.discord"),
    ] {
        for i in 0..10 {
            if let Ok(sock) =
                std::os::unix::net::UnixStream::connect(base.join(format!("discord-ipc-{i}")))
            {
                sock.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
                sock.set_write_timeout(Some(Duration::from_secs(3))).ok()?;
                return Some(sock);
            }
        }
    }
    None
}

/// Runs on a separate worker. Closing the pipe clears the presence.
pub fn run(current: impl Fn() -> Option<Lobby>) {
    let mut stream = None;
    let mut sent = None;
    let mut started = None;
    let mut next = Instant::now();
    let mut nonce = 0u64;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let Some(room) = current() else {
            if let Some(mut socket) = stream.take() {
                let clear = json!({"cmd":"SET_ACTIVITY","args":{"pid":std::process::id(),"activity":null},"nonce":"clear"});
                let _ = send(&mut socket, 1, clear.to_string().as_bytes());
            }
            started = None;
            sent = None;
            next = Instant::now();
            continue;
        };
        let start = *started.get_or_insert_with(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        });
        let now = Instant::now();
        if now < next {
            continue;
        }
        next = now + Duration::from_secs(5);
        if stream.is_none() {
            let Some(mut pipe) = connect() else { continue };
            if exchange(&mut pipe, 0, json!({"v":1,"client_id":APP})).is_err() {
                continue;
            }
            stream = Some(pipe);
        }
        if sent.is_some_and(|(prev, at)| {
            prev == room && now.duration_since(at) < Duration::from_secs(45)
        }) {
            continue;
        }
        nonce += 1;
        let msg = json!({"cmd":"SET_ACTIVITY","args":{"pid":std::process::id(),"activity":activity(room,start)},"nonce":nonce.to_string()});
        if exchange(stream.as_mut().unwrap(), 1, msg).is_err() {
            stream = None;
            sent = None;
        } else {
            sent = Some((room, now))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_activity_has_no_identifiers() {
        let a = activity(
            Lobby {
                public: false,
                host: true,
                count: 2,
            },
            123,
        );
        assert_eq!(a["details"], "Hosting a private lobby");
        assert_eq!(a["state"], "2 players");
        assert_eq!(a["timestamps"]["start"], 123);
        assert!(a.get("secrets").is_none() && a.get("party").is_none());
    }
    #[test]
    fn frame_uses_little_endian_and_byte_length() {
        let mut out = vec![];
        send(&mut out, 1, "é".as_bytes()).unwrap();
        assert_eq!(&out[..8], &[1, 0, 0, 0, 2, 0, 0, 0]);
    }
}

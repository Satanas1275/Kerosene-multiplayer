//! `Multi/settings.ini` and `Multi/status.ini`, next to the `.asi`.
//!
//! The settings are the mod's own: Kerosene's Addons page changes them while
//! the game runs, and the file can be edited by hand, so
//! it is re-read here rather than trusted once at startup, and a change bumps
//! [`Live::version`] so a live session can drop and redial with it.
//!
//! The status file goes the other way: what the mod is doing, checked once a
//! second for anything outside the game to read (state, node, code, players,
//! ping, last event).

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::config::Config;
use crate::share::Status;

pub struct Live {
    settings: PathBuf,
    status: PathBuf,
    cfg: Mutex<Config>,
    text: Mutex<String>,
    dirty: AtomicBool,
    worker: OnceLock<std::thread::Thread>,
    last_status: Mutex<Option<(String, Instant)>>,
    version: AtomicU64,
}

impl Live {
    /// `settings` and `status` may be empty: then the file is never read or
    /// written and the settings stay what they were at startup (`multiprobe`).
    pub fn new(settings: PathBuf, status: PathBuf, cfg: Config) -> Live {
        Live {
            settings,
            status,
            cfg: Mutex::new(cfg),
            text: Mutex::new(String::new()),
            dirty: AtomicBool::new(false),
            worker: OnceLock::new(),
            last_status: Mutex::new(None),
            version: AtomicU64::new(0),
        }
    }

    pub(crate) fn settings_path(&self) -> Option<&std::path::Path> {
        self.settings.file_name().map(|_| self.settings.as_path())
    }

    /// The settings as last read.
    pub fn config(&self) -> Config {
        self.cfg.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// A number that changes whenever the file does.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    /// One worker owns disk I/O. It never holds the config lock across a
    /// filesystem operation. A later menu edit always wins over a stale read.
    pub fn reload(&self) -> bool {
        if self.settings.as_os_str().is_empty() {
            return false;
        }
        let _ = self.worker.get_or_init(std::thread::current);
        let Ok(mut last) = self.text.lock() else { return false };
        if self.dirty.swap(false, Ordering::AcqRel) {
            let text = self.config().to_text();
            if std::fs::write(&self.settings, &text).is_ok() {
                *last = text;
            } else {
                self.dirty.store(true, Ordering::Release);
            }
            return false;
        }
        let Ok(text) = std::fs::read_to_string(&self.settings) else { return false };
        if text == *last {
            return false;
        }
        let cfg = Config::parse(&text);
        let Ok(mut slot) = self.cfg.lock() else { return false };
        if self.dirty.load(Ordering::Acquire) {
            return false;
        }
        *last = text;
        *slot = cfg;
        self.version.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Publish locally immediately. Wake the worker without blocking the
    /// game or relay on disk writes. Own edits never force a reconnect.
    pub fn save(&self, cfg: &Config) {
        let Ok(mut slot) = self.cfg.lock() else { return };
        if *slot == *cfg {
            return;
        }
        slot.clone_from(cfg);
        if !self.settings.as_os_str().is_empty() {
            self.dirty.store(true, Ordering::Release);
            if let Some(worker) = self.worker.get() {
                worker.unpark();
            }
        }
    }

    /// Writes what the mod is doing, for anything outside the game to read.
    pub fn publish(&self, status: &Status, peers: usize) {
        if self.status.as_os_str().is_empty() {
            return;
        }
        let state = if !status.enabled {
            "off"
        } else if status.connected {
            "connected"
        } else if status.error.is_empty() {
            "connecting"
        } else {
            "error"
        };
        let report = status.solo_check.as_ref()
            .filter(|(at, _)| status.connected && status.role == "host"
                && at.elapsed() < std::time::Duration::from_secs(3))
            .map(|(_, line)| one_line(line)).unwrap_or_default();
        let players = status.lobby_size(|| peers);
        let discord_rpc = u8::from(self.config().discord_rpc);
        let lobby_size = players;
        let (node_status, seconds_remaining) = status.countdown()
            .map_or(("", 0), |(action, left)| (action.label(), left));
        let text = format!(
            "# Kerosene Multi: what the mod is doing.  Updated by the worker; Kerosene's\n\
             # Multiplayer tab reads it and the mod itself never does.\n\
             discord_rpc={discord_rpc}\n\
             lobby_size={lobby_size}\n\
             state={state}\n\
             node_status={node_status}\n\
             seconds_remaining={seconds_remaining}\n\
             role={}\n\
             node={}\n\
             node_id={}\n\
             room={}\n\
             solo_check={report}\n\
             code={}\n\
             players={players}\n\
             ping={}\n\
             note={}\n",
            one_line(&status.role),
            one_line(&status.node),
            one_line(&status.node_id),
            one_line(&status.room),
            one_line(&status.code),
            status.ping_ms,
            one_line(&status.note),
        );
        // The Linux Discord helper expires a heartbeat after five seconds,
        // and multiprobe after eight. Refresh even an unchanged live lobby.
        let Ok(mut cache) = self.last_status.lock() else { return };
        if let Some((previous, at)) = cache.as_ref()
            && previous == &text
            && (!status.connected || at.elapsed() < Duration::from_secs(2))
            && self.status.is_file()
        {
            return;
        }
        if std::fs::write(&self.status, &text).is_ok() {
            *cache = Some((text, Instant::now()));
        }
    }
}

/// A value that stays on its line: the tab reads this file a line at a time.
fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kerosene-multi-live-{}-{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn a_changed_file_is_noticed_once() {
        let dir = temp("reload");
        let settings = dir.join("settings.ini");
        std::fs::write(&settings, "enabled=1\nlobby_code=ABC234\n").unwrap();
        let live = Live::new(settings.clone(), dir.join("status.ini"), Config::default());
        assert!(live.reload());
        assert_eq!(live.config().lobby_code, "ABC234");
        let version = live.version();
        assert!(!live.reload()); // the same text is not a change
        assert_eq!(live.version(), version);

        std::fs::write(&settings, "enabled=0\n").unwrap();
        assert!(live.reload());
        assert!(!live.config().enabled);
        assert_ne!(live.version(), version);
    }

    #[test]
    fn saving_is_not_someone_else_editing_the_file() {
        let dir = temp("save");
        let settings = dir.join("settings.ini");
        std::fs::write(&settings, "enabled=0\n").unwrap();
        let live = Live::new(settings.clone(), dir.join("status.ini"), Config::default());
        assert!(live.reload());
        let version = live.version();

        let cfg = Config { enabled: true, name: "satanas".into(), ..live.config() };
        live.save(&cfg);
        assert!(!live.reload()); // our own write is already known
        assert_eq!(live.version(), version);
        assert_eq!(live.config().name, "satanas");
        let text = std::fs::read_to_string(&settings).unwrap();
        assert!(text.contains("\nname=satanas\n"));
        assert!(text.contains("\nenabled=1\n"));
        assert_eq!(Config::parse(&text), cfg);
    }

    #[test]
    fn menu_writes_coalesce_and_retry_without_reconnecting() {
        let dir = temp("missing-parent");
        let sub = dir.join(format!("retry-{:?}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let settings = sub.join("settings.ini");
        let live = Live::new(settings.clone(), PathBuf::new(), Config::default());
        let mut cfg = live.config();
        cfg.enabled = true;
        live.save(&cfg);
        assert!(live.config().enabled);
        assert!(!live.reload());
        assert!(live.dirty.load(Ordering::Acquire));
        std::fs::create_dir(&sub).unwrap();
        cfg.name = "latest".into();
        live.save(&cfg);
        assert!(!settings.exists());
        assert!(!live.reload());
        assert_eq!(Config::parse(&std::fs::read_to_string(settings).unwrap()), cfg);
        assert_eq!(live.version(), 0);
    }

    #[test]
    fn unchanged_connected_status_keeps_a_heartbeat() {
        let path = temp("heartbeat").join("status.ini");
        let live = Live::new(PathBuf::new(), path.clone(), Config::default());
        let status = Status { enabled: true, connected: true, ..Status::default() };
        live.publish(&status, 1);
        let first = live.last_status.lock().unwrap().as_ref().unwrap().1;
        live.publish(&status, 1);
        assert_eq!(first, live.last_status.lock().unwrap().as_ref().unwrap().1);
        live.last_status.lock().unwrap().as_mut().unwrap().1 -= Duration::from_secs(3);
        live.publish(&status, 1);
        assert!(live.last_status.lock().unwrap().as_ref().unwrap().1 >= first);
        std::fs::remove_file(&path).unwrap();
        live.publish(&status, 1);
        assert!(path.exists());
    }

    #[test]
    fn no_file_is_no_change_and_no_write() {
        let live = Live::new(PathBuf::new(), PathBuf::new(), Config::default());
        assert!(!live.reload());
        assert_eq!(live.version(), 0);
        live.publish(&Status::default(), 0);
    }

    #[test]
    fn the_status_file_says_what_the_tab_shows() {
        let dir = temp("publish");
        let status = dir.join("status.ini");
        let live = Live::new(dir.join("settings.ini"), status.clone(), Config::default());
        let connected = Status {
            enabled: true,
            connected: true,
            solo_check: Some((std::time::Instant::now(), "same-car".into())),
            node: "ROCKNITE EU-FR 1".into(),
            code: "ABC234".into(),
            role: "host".into(),
            ping_ms: 48,
            note: "Multi: lobby ABC234\nsecond line".into(),
            ..Status::default()
        };
        live.publish(&connected, 2);
        let text = std::fs::read_to_string(&status).unwrap();
        assert!(text.contains("state=connected\n"));
        assert!(text.contains("role=host\n"));
        assert!(text.contains("node=ROCKNITE EU-FR 1\n"));
        assert!(text.contains("code=ABC234\n"));
        assert!(text.contains("players=3\n"));
        assert!(text.contains("ping=48\n"));
        assert!(text.contains("note=Multi: lobby ABC234 second line\n"));

        live.publish(&Status {
            room: "public::abc".into(), node_id: "eu-1".into(), code: String::new(),
            ..connected
        }, 1);
        let text = std::fs::read_to_string(&status).unwrap();
        assert!(text.contains("solo_check=same-car\n"));
        assert!(text.contains("room=public::abc\n"));
        assert!(text.contains("node_id=eu-1\n"));

        live.publish(&Status { enabled: false, ..Status::default() }, 0);
        let text = std::fs::read_to_string(&status).unwrap();
        assert!(text.contains("solo_check=\n"));
        assert!(text.contains("state=off\n"));
        assert!(text.contains("players=0\n"));
        assert!(text.contains("node=\n"));
    }
}

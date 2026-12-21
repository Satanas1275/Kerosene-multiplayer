//! Lobby-scoped transient chat. Names come from peer state, never from chat payloads.
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};
const LIMIT: usize = 120;
const RATE: Duration = Duration::from_millis(650);
#[derive(Default)]
struct State {
    active: bool,
    joined: bool,
    banned: bool,
    draft: Option<String>,
    pending: VecDeque<String>,
    history: VecDeque<(Instant, String)>,
    recent: HashMap<String, Instant>,
}
#[derive(Default)]
pub struct Chat(Mutex<State>);

fn clean(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'~')
        })
        .take(LIMIT)
        .collect::<String>()
        .trim()
        .to_owned()
}

impl Chat {
    pub fn reset(&self, joined: bool) {
        self.session(joined, true);
    }
    pub fn enable(&self, enabled: bool) {
        if let Ok(mut s) = self.0.lock() {
            *s = State {
                joined: s.joined,
                banned: s.banned,
                active: enabled && s.joined,
                ..State::default()
            };
        }
    }
    pub fn session(&self, joined: bool, enabled: bool) {
        if let Ok(mut s) = self.0.lock() {
            *s = State {
                joined,
                active: joined && enabled,
                ..State::default()
            }
        }
    }
    pub fn set_banned(&self, banned: bool) -> bool {
        let Ok(mut s) = self.0.lock() else {
            return false;
        };
        let changed = s.banned != banned;
        s.banned = banned;
        if banned {
            s.pending.clear();
            s.draft = None;
        }
        changed
    }
    pub fn banned(&self) -> bool {
        self.0.lock().is_ok_and(|s| s.banned)
    }
    pub fn active(&self) -> bool {
        self.0.lock().is_ok_and(|s| s.active)
    }
    pub fn draft(&self) -> Option<String> {
        self.0.lock().ok()?.draft.clone()
    }
    pub fn begin(&self) {
        if let Ok(mut s) = self.0.lock()
            && s.active
            && !s.banned
        {
            s.draft = Some(String::new())
        }
    }
    pub fn cancel(&self) {
        if let Ok(mut s) = self.0.lock() {
            s.draft = None;
        }
    }
    pub fn edit(&self, text: &str, backspace: bool) {
        if let Ok(mut s) = self.0.lock()
            && let Some(line) = s.draft.as_mut()
        {
            if backspace {
                line.pop();
            }
            let left = LIMIT.saturating_sub(line.chars().count());
            line.extend(
                text.chars()
                    .filter(|c| !c.is_control() && *c != '~')
                    .take(left),
            );
        }
    }
    pub fn submit(&self) -> Result<(), &'static str> {
        let mut s = self.0.lock().map_err(|_| "Chat unavailable")?;
        let Some(line) = s.draft.take() else {
            return Ok(());
        };
        if line.trim().is_empty() {
            return Ok(());
        }
        if let Err(reason) = Self::append(&mut s, "", "You", &line) {
            s.draft = Some(line);
            return Err(reason);
        }
        Ok(())
    }
    pub fn send(&self, text: &str) -> Result<(), &'static str> {
        self.post("", "You", text)
    }
    pub fn receive(&self, id: &str, name: &str, text: &str) {
        if !id.is_empty() && id.len() <= 128 && text.len() <= LIMIT * 4 {
            let _ = self.post(id, name, text);
        }
    }
    fn post(&self, id: &str, name: &str, text: &str) -> Result<(), &'static str> {
        let mut s = self.0.lock().map_err(|_| "Chat unavailable")?;
        Self::append(&mut s, id, name, text)
    }
    fn append(s: &mut State, id: &str, name: &str, text: &str) -> Result<(), &'static str> {
        if id.is_empty() && s.banned {
            return Err("The host has blocked your text chat");
        }
        if !s.active {
            return Err("Join a lobby and enable chat first");
        }
        let msg = clean(text);
        if msg.is_empty() {
            return Err("Empty message");
        }
        if text.chars().count() > LIMIT {
            return Err("Use at most 120 characters");
        }
        let now = Instant::now();
        s.recent.retain(|_, at| now.duration_since(*at) < RATE);
        if s.recent.contains_key(id) || s.recent.len() >= 64 {
            return Err("Slow down");
        }
        if id.is_empty() {
            if s.pending.len() >= 4 {
                return Err("Chat queue full");
            }
            s.pending.push_back(msg.clone());
        }
        s.recent.insert(id.to_owned(), now);
        let who: String = clean(name).chars().take(20).collect();
        if s.history.len() >= 24 {
            s.history.pop_front();
        }
        s.history.push_back((now, format!("{who}: {msg}")));
        Ok(())
    }
    pub fn take(&self) -> Option<String> {
        self.0.lock().ok()?.pending.pop_front()
    }
    pub fn lines(&self, expanded: bool) -> Vec<String> {
        let Ok(s) = self.0.lock() else { return vec![] };
        let mut lines = vec![];
        for (at, line) in s.history.iter().rev() {
            if !expanded && at.elapsed() > Duration::from_secs(10) {
                break;
            }
            let chars: Vec<_> = line.chars().collect();
            for chunk in chars.chunks(48).rev() {
                lines.push(chunk.iter().collect());
            }
            if lines.len() >= if expanded { 12 } else { 4 } {
                break;
            }
        }
        lines.reverse();
        lines
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn read_only_chat_survives_toggling_and_clears_queued_text() {
        let c = Chat::default();
        c.reset(true);
        c.send("pending").unwrap();
        c.set_banned(true);
        assert!(c.take().is_none());
        c.enable(false);
        c.enable(true);
        c.begin();
        assert!(c.draft().is_none());
        assert!(c.send("no").is_err());
        c.receive("peer", "Alice", "yes");
        assert_eq!(c.lines(true), vec!["Alice: yes"]);
        c.reset(true);
        assert!(!c.banned());
    }

    #[test]
    fn live_switch_drops_drafts_and_never_joins_a_session() {
        let c = super::Chat::default();
        c.enable(true);
        assert!(!c.active());
        c.session(true, false);
        c.enable(true);
        c.send("hello").unwrap();
        c.begin();
        c.enable(false);
        assert!(c.draft().is_none() && c.take().is_none() && !c.active());
        c.enable(true);
        assert!(c.active() && c.lines(true).is_empty());
    }

    use super::*;
    #[test]
    fn typed_chat_is_unicode_and_clears_on_session_change() {
        let c = Chat::default();
        c.reset(true);
        c.begin();
        c.edit("Ça va !", false);
        c.edit("?", true);
        c.submit().unwrap();
        assert_eq!(c.take().as_deref(), Some("Ça va ?"));
        c.begin();
        c.edit(&"é".repeat(150), false);
        assert_eq!(c.draft().unwrap().chars().count(), 120);
        c.reset(false);
        c.reset(true);
        c.submit().unwrap();
        assert!(c.take().is_none());
    }
    #[test]
    fn no_cross_lobby_messages() {
        let c = Chat::default();
        assert!(c.send("hey").is_err());
        c.reset(true);
        c.send("hello").unwrap();
        assert!(c.send("spam").is_err());
        assert_eq!(c.take().as_deref(), Some("hello"));
        assert!(c.take().is_none());
        c.reset(true);
        c.send("cancel").unwrap();
        c.reset(false);
        assert!(c.take().is_none());
        assert!(c.lines(true).is_empty());
    }
    #[test]
    fn filter_controls_and_floods() {
        let c = Chat::default();
        c.reset(true);
        c.receive("a", "Lou", "salut\nça\0 va ?");
        c.receive("a", "Lou", "spam");
        c.receive("b", "Jim", &"x".repeat(121));
        assert_eq!(c.lines(false), vec!["Lou: salut ça va ?"]);
    }
}

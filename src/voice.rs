//! Bounded lobby audio. Each Opus packet contains 60 ms of mono speech.
//! The network thread never opens audio devices or decodes peer input.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
#[cfg(windows)]
mod device;

#[cfg(any(windows, test))]
const RATE: i32 = 16000;
#[cfg(any(windows, test))]
const FRAME: usize = 960;
const MAX: usize = 400;
const STALE: Duration = Duration::from_millis(300);
#[cfg(any(windows, test))]
type Pcm = [i16; FRAME];
#[derive(Debug, Default, PartialEq, Clone, Copy)]
#[repr(i32)]
pub enum Mode {
    #[default]
    Off,
    Push,
    Open,
}
#[cfg(any(windows, test))]
impl Mode {
    fn transmitting(self, permitted: bool, armed: bool, down: bool) -> bool {
        permitted && (self == Self::Open || (self == Self::Push && armed && down))
    }
}
#[derive(Default)]
pub struct Voice(Mutex<State>);
#[derive(Default)]
struct State {
    mode: Mode,
    input: String,
    output: String,
    key: i32,
    held: Option<bool>,
    joined: bool,
    generation: u64,
    banned: bool,
    outgoing: VecDeque<(Instant, Vec<u8>)>,
    volumes: HashMap<String, u16>,
    proximity: bool,
    incoming: HashMap<String, VecDeque<(Instant, Vec<u8>, u16)>>,
    focus: Option<Instant>,
    mic: bool,
    speaker: Option<(Instant, String, String)>,
    error: Option<&'static str>,
}

impl State {
    #[cfg(any(windows, test))]
    fn enqueue(&mut self, encoded: Vec<u8>) {
        if self.banned {
            return;
        }
        if self.outgoing.len() >= 3 {
            self.outgoing.pop_front();
        }
        self.outgoing.push_back((Instant::now(), encoded));
    }
    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.outgoing.clear();
        self.incoming.clear();
        self.focus = None;
        self.held = Some(false);
        self.mic = false;
        self.speaker = None;
        self.error = None;
    }
    fn active(&self) -> Option<u64> {
        (self.mode != Mode::Off && self.joined).then_some(self.generation)
    }
}
impl Voice {
    pub fn foreground(&self, ready: bool, held: Option<bool>) {
        if let Ok(mut s) = self.0.lock() {
            if !ready || (s.mode == Mode::Push && held == Some(false)) {
                s.outgoing.clear();
                s.mic = false;
            }
            s.held = held;
            s.focus = ready.then(Instant::now)
        }
    }
    pub fn session(&self, joined: bool) {
        if let Ok(mut s) = self.0.lock() {
            s.clear();
            s.volumes.clear();
            s.banned = false;
            s.joined = joined
        }
    }
    pub fn set_banned(&self, banned: bool) -> bool {
        let Ok(mut s) = self.0.lock() else {
            return false;
        };
        let changed = s.banned != banned;
        s.banned = banned;
        if banned {
            s.mic = false;
            s.outgoing.clear();
        }
        changed
    }

    pub fn volume(&self, id: &str) -> u16 {
        self.0
            .lock()
            .ok()
            .and_then(|s| s.volumes.get(id).copied())
            .unwrap_or(100)
    }
    pub fn set_volume(&self, id: &str, value: i32) {
        let Ok(mut s) = self.0.lock() else { return };
        if !s.joined || id.is_empty() {
            return;
        }
        let gain = value.clamp(0, 200) as u16;
        if gain == 100 {
            s.volumes.remove(id);
        } else {
            s.volumes.insert(id.into(), gain);
        }
        if gain == 0 {
            s.incoming.remove(id);
            if s.speaker.as_ref().is_some_and(|(_, uid, _)| uid == id) {
                s.speaker = None;
            }
        }
    }
    pub fn configure(&self, cfg: &crate::config::Config) {
        let key = crate::config::key_code(&cfg.voice_key) as i32;
        let Ok(mut s) = self.0.lock() else { return };
        if s.proximity != cfg.voice_proximity {
            s.proximity = cfg.voice_proximity;
            s.incoming.clear();
            s.speaker = None;
        }
        if s.mode != cfg.voice
            || s.input != cfg.voice_input
            || s.output != cfg.voice_output
            || s.key != key
        {
            s.clear();
            s.mode = cfg.voice;
            s.input.clone_from(&cfg.voice_input);
            s.output.clone_from(&cfg.voice_output);
            s.key = key;
        }
    }
    #[cfg(test)]
    pub fn enable(&self, enabled: bool) {
        if let Ok(mut s) = self.0.lock() {
            s.clear();
            s.mode = if enabled { Mode::Push } else { Mode::Off }
        }
    }
    pub fn take(&self) -> Option<Vec<u8>> {
        let mut s = self.0.lock().ok()?;
        while let Some((at, data)) = s.outgoing.pop_front() {
            if at.elapsed() < STALE {
                return Some(data);
            }
        }
        None
    }
    #[cfg(test)]
    fn receive(&self, id: &str, name: &str, data: &str) {
        self.receive_at(id, name, data, None);
    }
    pub fn receive_at(&self, id: &str, name: &str, data: &str, distance: Option<f32>) {
        if data.len() <= 536
            && let Ok(bytes) = STANDARD.decode(data)
        {
            self.receive_opus(id, name, bytes, distance);
        }
    }
    pub fn receive_opus(&self, id: &str, name: &str, bytes: Vec<u8>, distance: Option<f32>) {
        if id.is_empty() || id.len() > 128 {
            return;
        }
        let Ok(mut s) = self.0.lock() else { return };
        if s.active().is_none()
            || s.volumes.get(id) == Some(&0)
            || (s.incoming.len() >= 8 && !s.incoming.contains_key(id))
        {
            return;
        }
        let level = if s.proximity {
            let Some(d) = distance.filter(|v| v.is_finite() && *v >= 0.) else {
                return;
            };
            (((35. - d) / 30.).clamp(0., 1.) * 1000.).round() as u16
        } else {
            1000
        };
        if level == 0 {
            s.incoming.remove(id);
            return;
        }
        if bytes.is_empty() || bytes.len() > MAX {
            return;
        }
        let q = s.incoming.entry(id.into()).or_default();
        if q.len() >= 4 {
            q.pop_front();
        }
        let now = Instant::now();
        q.push_back((now, bytes, level));
        s.speaker = Some((
            now,
            id.into(),
            name.chars().filter(|c| !c.is_control()).take(20).collect(),
        ));
    }
    pub fn indicator(&self) -> Option<String> {
        let s = self.0.lock().ok()?;
        if let Some(e) = s.error {
            return Some(e.into());
        }
        if s.mic {
            return Some(
                if s.mode == Mode::Open {
                    "MIC   Open"
                } else {
                    "MIC   Talking"
                }
                .into(),
            );
        }
        s.speaker
            .as_ref()
            .filter(|(at, _, _)| at.elapsed() < Duration::from_millis(450))
            .map(|(_, _, n)| format!("VOICE   {n}"))
    }
}

#[cfg(any(test, windows))]
mod audio {
    use super::*;
    use opus_pure::{Application, OpusDecoder, OpusEncoder};
    pub(super) fn encoder() -> Option<OpusEncoder> {
        let mut enc = OpusEncoder::new(RATE, 1, Application::Voip).ok()?;
        enc.bitrate_bps = 20000;
        Some(enc)
    }
    pub(super) fn encode(enc: &mut OpusEncoder, pcm: &Pcm) -> Option<Vec<u8>> {
        let mut bytes = [0u8; MAX];
        let len = enc.encode_s16(pcm, FRAME, &mut bytes).ok()?;
        Some(bytes[..len].to_vec())
    }
    #[derive(Default)]
    pub(super) struct Mixer(HashMap<String, (Instant, OpusDecoder)>);
    impl Mixer {
        pub(super) fn mix(&mut self, packets: Vec<(String, Vec<u8>, u16)>) -> Option<Pcm> {
            self.0
                .retain(|_, (at, _)| at.elapsed() < Duration::from_secs(2));
            let mut samples = [0i32; FRAME];
            let mut any = false;
            for (uid, bytes, gain) in packets {
                if !self.0.contains_key(&uid) {
                    if self.0.len() >= 8 {
                        continue;
                    }
                    let Ok(dec) = OpusDecoder::new(RATE, 1) else {
                        continue;
                    };
                    self.0.insert(uid.clone(), (Instant::now(), dec));
                }
                let Some((at, decoder)) = self.0.get_mut(&uid) else {
                    continue;
                };
                let mut pcm = [0; FRAME];
                if decoder.decode_s16(&bytes, FRAME, &mut pcm).ok() != Some(FRAME) {
                    continue;
                }
                *at = Instant::now();
                any = true;
                for (dst, sample) in samples.iter_mut().zip(pcm) {
                    *dst += i32::from(sample) * i32::from(gain) / 100
                }
            }
            any.then(|| samples.map(|v| v.clamp(-32768, 32767) as i16))
        }
    }
}
#[cfg(any(test, windows))]
impl Voice {
    #[cfg(test)]
    pub(crate) fn send_test_tone(&self) -> bool {
        let pcm = std::array::from_fn(|i| ((i as f32 * 0.17).sin() * 9000.) as i16);
        let frame = audio::encode(&mut audio::encoder().unwrap(), &pcm).unwrap();
        let mut s = self.0.lock().unwrap();
        s.enqueue(frame);
        !s.outgoing.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn heard_test_tone(&self) -> bool {
        let generation = self.0.lock().unwrap().active().unwrap();
        audio::Mixer::default()
            .mix(self.packets(generation))
            .is_some_and(|samples| samples.iter().any(|s| s.unsigned_abs() > 300))
    }

    #[cfg(test)]
    fn capture(&self, generation: u64, encoded: Vec<u8>) {
        if let Ok(mut s) = self.0.lock()
            && s.active() == Some(generation)
        {
            s.enqueue(encoded);
        }
    }
    fn packets(&self, generation: u64) -> Vec<(String, Vec<u8>, u16)> {
        let mut out = vec![];
        if let Ok(mut s) = self.0.lock()
            && s.active() == Some(generation)
        {
            let s = &mut *s;
            let volumes = &s.volumes;
            s.incoming.retain(|id, q| {
                while let Some((at, bytes, level)) = q.pop_front() {
                    if at.elapsed() < STALE {
                        let gain = volumes.get(id).copied().unwrap_or(100);
                        let gain = (u32::from(gain) * u32::from(level) + 500) / 1000;
                        out.push((id.clone(), bytes, gain as u16));
                        break;
                    }
                }
                !q.is_empty()
            })
        }
        out
    }
}
#[cfg(windows)]
pub use device::{devices, run};
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mode_and_device_changes_cancel_pending_audio() {
        assert!(!Mode::Off.transmitting(true, true, true));
        assert!(!Mode::Push.transmitting(true, false, true));
        assert!(Mode::Push.transmitting(true, true, true));
        assert!(!Mode::Open.transmitting(false, true, true));
        assert!(Mode::Open.transmitting(true, false, false));
        let v = Voice::default();
        v.session(true);
        let mut cfg = crate::config::Config::parse("voice=open");
        v.configure(&cfg);
        let g = v.0.lock().unwrap().active().unwrap();
        v.capture(g, "old".into());
        cfg.voice_input = "USB".into();
        v.configure(&cfg);
        v.capture(g, "stale".into());
        assert!(v.take().is_none());
    }
    #[test]
    fn proximity_is_local_optional_and_combines_with_volume() {
        let v = Voice::default();
        v.session(true);
        let mut cfg = crate::config::Config::parse("voice=1");
        v.configure(&cfg);
        let generation = v.0.lock().unwrap().active().unwrap();
        let gain = |d| {
            v.receive_at("x", "Alice", "YQ==", d);
            v.packets(generation).first().map(|p| p.2)
        };
        assert_eq!(gain(Some(900.)), Some(100));
        assert_eq!(gain(None), Some(100));
        cfg.voice_proximity = true;
        v.configure(&cfg);
        v.set_volume("x", 150);
        assert_eq!(gain(Some(5.)), Some(150));
        assert_eq!(gain(Some(20.)), Some(75));
        assert_eq!(gain(Some(35.)), None);
        assert_eq!(gain(None), None);
        assert_eq!(gain(Some(f32::NAN)), None);
        cfg.voice_proximity = false;
        v.configure(&cfg);
        assert_eq!(gain(Some(900.)), Some(150));
    }

    #[test]
    fn gains_are_local_to_each_uid_and_lobby() {
        let v = Voice::default();
        v.session(true);
        v.enable(true);
        let generation = v.0.lock().unwrap().active().unwrap();
        let pcm = std::array::from_fn(|i| ((i as f32 * 0.17).sin() * 24000.) as i16);
        let frame = audio::encode(&mut audio::encoder().unwrap(), &pcm).unwrap();
        let mix = || audio::Mixer::default().mix(v.packets(generation));
        v.receive_opus("x", "Alex", frame.clone(), None);
        let original = mix().unwrap();
        v.receive_opus("x", "Alex", frame.clone(), None);
        v.set_volume("x", -1);
        assert!(v.indicator().is_none());
        v.receive_opus("x", "Alex", frame.clone(), None);
        assert!(mix().is_none());
        assert_eq!(v.volume("y"), 100);
        v.set_volume("x", 240);
        assert_eq!(v.volume("x"), 200);
        v.set_volume("y", 50);
        v.receive_opus("x", "Alex", frame.clone(), None);
        v.receive_opus("y", "Alex", frame.clone(), None);
        assert_eq!(
            mix().unwrap(),
            original.map(|x| {
                let x = i32::from(x);
                (2 * x + x / 2).clamp(-32768, 32767) as i16
            })
        );
        v.enable(false);
        v.enable(true);
        assert_eq!(v.volume("y"), 50);
        v.session(false);
        v.session(true);
        assert_eq!(v.volume("x"), 100);
        assert_eq!(v.volume("y"), 100);
    }

    #[test]
    fn speech_roundtrip_and_lobby_isolation() {
        let v = Voice::default();
        v.session(true);
        assert!(v.0.lock().unwrap().active().is_none());
        v.enable(true);
        let gen_id = v.0.lock().unwrap().active().unwrap();
        let pcm = std::array::from_fn(|i| ((i as f32 * 0.17).sin() * 9000.) as i16);
        let frame = audio::encode(&mut audio::encoder().unwrap(), &pcm).unwrap();
        v.capture(gen_id, frame.clone());
        v.receive_opus("x", "Alice", v.take().unwrap(), None);
        v.receive_opus("y", "Bob", frame.clone(), None);
        let packets = v.packets(gen_id);
        assert_eq!(packets.len(), 2);
        let pcm = audio::Mixer::default().mix(packets).unwrap();
        assert!(pcm.iter().any(|s| s.unsigned_abs() > 300));
        v.receive_opus("x", "Alice", frame.clone(), None);
        v.session(false);
        v.session(true);
        v.capture(gen_id, frame);
        assert!(v.take().is_none() && v.packets(gen_id).is_empty() && v.indicator().is_none());
    }
    #[test]
    fn mute_and_bound_queues() {
        let v = Voice::default();
        v.enable(true);
        v.session(true);
        v.receive("x", "a", "bad!");
        v.receive("x", "a", &"A".repeat(540));
        assert!(v.indicator().is_none());
        for _ in 0..50 {
            v.receive("x", "a", "YQ==")
        }
        assert_eq!(v.0.lock().unwrap().incoming["x"].len(), 4);
        v.enable(false);
        v.receive("x", "a", "YQ==");
        assert!(v.indicator().is_none());
    }
}

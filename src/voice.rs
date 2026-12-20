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
#[derive(Default)]
pub struct Voice(Mutex<State>);
#[derive(Default)]
struct State {
    enabled: bool,
    joined: bool,
    generation: u64,
    outgoing: VecDeque<(Instant, String)>,
    incoming: HashMap<String, VecDeque<(Instant, Vec<u8>)>>,
    focus: Option<Instant>,
    mic: bool,
    speaker: Option<(Instant, String)>,
    error: Option<&'static str>,
}

impl State {
    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.outgoing.clear();
        self.incoming.clear();
        self.focus = None;
        self.mic = false;
        self.speaker = None;
        self.error = None;
    }
    fn active(&self) -> Option<u64> {
        (self.enabled && self.joined).then_some(self.generation)
    }
}
impl Voice {
    pub fn foreground(&self, ready: bool) {
        if let Ok(mut s) = self.0.lock() {
            s.focus = ready.then(Instant::now)
        }
    }
    pub fn session(&self, joined: bool) {
        if let Ok(mut s) = self.0.lock() {
            s.clear();
            s.joined = joined
        }
    }
    pub fn enable(&self, enabled: bool) {
        if let Ok(mut s) = self.0.lock() {
            s.clear();
            s.enabled = enabled
        }
    }
    pub fn take(&self) -> Option<String> {
        let mut s = self.0.lock().ok()?;
        while let Some((at, data)) = s.outgoing.pop_front() {
            if at.elapsed() < STALE {
                return Some(data);
            }
        }
        None
    }
    pub fn receive(&self, id: &str, name: &str, data: &str) {
        if id.is_empty() || id.len() > 128 || data.len() > 536 {
            return;
        }
        let Ok(mut s) = self.0.lock() else { return };
        if s.active().is_none() || (s.incoming.len() >= 8 && !s.incoming.contains_key(id)) {
            return;
        }
        let Ok(bytes) = STANDARD.decode(data) else {
            return;
        };
        if bytes.is_empty() || bytes.len() > MAX {
            return;
        }
        let q = s.incoming.entry(id.into()).or_default();
        if q.len() >= 4 {
            q.pop_front();
        }
        let now = Instant::now();
        q.push_back((now, bytes));
        s.speaker = Some((
            now,
            name.chars().filter(|c| !c.is_control()).take(20).collect(),
        ));
    }
    pub fn indicator(&self) -> Option<String> {
        let s = self.0.lock().ok()?;
        if let Some(e) = s.error {
            return Some(e.into());
        }
        if s.mic {
            return Some("MIC   Talking".into());
        }
        s.speaker
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Duration::from_millis(450))
            .map(|(_, n)| format!("VOICE   {n}"))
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
    pub(super) fn encode(enc: &mut OpusEncoder, pcm: &Pcm) -> Option<String> {
        let mut bytes = [0u8; MAX];
        let len = enc.encode_s16(pcm, FRAME, &mut bytes).ok()?;
        Some(STANDARD.encode(&bytes[..len]))
    }
    #[derive(Default)]
    pub(super) struct Mixer(HashMap<String, (Instant, OpusDecoder)>);
    impl Mixer {
        pub(super) fn mix(&mut self, packets: Vec<(String, Vec<u8>)>) -> Option<Pcm> {
            self.0
                .retain(|_, (at, _)| at.elapsed() < Duration::from_secs(2));
            let mut samples = [0i32; FRAME];
            let mut any = false;
            for (uid, bytes) in packets {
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
                    *dst += i32::from(sample)
                }
            }
            any.then(|| samples.map(|v| v.clamp(-32768, 32767) as i16))
        }
    }
}
#[cfg(any(test, windows))]
impl Voice {
    fn capture(&self, generation: u64, encoded: String) {
        if let Ok(mut s) = self.0.lock()
            && s.active() == Some(generation)
        {
            if s.outgoing.len() >= 3 {
                s.outgoing.pop_front();
            }
            s.outgoing.push_back((Instant::now(), encoded));
        }
    }
    fn packets(&self, generation: u64) -> Vec<(String, Vec<u8>)> {
        let mut out = vec![];
        if let Ok(mut s) = self.0.lock()
            && s.active() == Some(generation)
        {
            s.incoming.retain(|id, q| {
                while let Some((at, bytes)) = q.pop_front() {
                    if at.elapsed() < STALE {
                        out.push((id.clone(), bytes));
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
pub use device::run;
#[cfg(test)]
mod tests {
    use super::*;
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
        v.receive("x", "Alice", &v.take().unwrap());
        v.receive("y", "Bob", &frame);
        let packets = v.packets(gen_id);
        assert_eq!(packets.len(), 2);
        let pcm = audio::Mixer::default().mix(packets).unwrap();
        assert!(pcm.iter().any(|s| s.unsigned_abs() > 300));
        v.receive("x", "Alice", &frame);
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

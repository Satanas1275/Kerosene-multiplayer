//! Polling WinMM keeps callbacks out of the game and relay threads.
use super::{Duration, FRAME, Instant, Pcm, RATE, VecDeque, Voice, audio};
use crate::share::Shared;
use std::{ffi::c_void, ptr, sync::Arc};
use windows_sys::Win32::{
    Media::Audio::*,
    UI::{
        Input::KeyboardAndMouse::GetAsyncKeyState,
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    },
};

const HEADER: u32 = size_of::<WAVEHDR>() as u32;
#[repr(C, align(8))]
struct Block {
    header: WAVEHDR,
    samples: Pcm,
}
struct Device {
    handle: *mut c_void,
    input: bool,
    queue: VecDeque<*mut Block>,
}

impl Device {
    fn open(input: bool) -> Option<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut handle = ptr::null_mut();
        let err = unsafe {
            if input {
                waveInOpen(&mut handle, WAVE_MAPPER, &format, 0, 0, 0)
            } else {
                waveOutOpen(&mut handle, WAVE_MAPPER, &format, 0, 0, 0)
            }
        };
        if err != 0 {
            return None;
        }
        let mut dev = Self {
            handle,
            input,
            queue: VecDeque::new(),
        };
        if input {
            for _ in 0..3 {
                dev.submit([0; FRAME])?;
            }
            if unsafe { waveInStart(handle) } != 0 {
                return None;
            }
        }
        Some(dev)
    }
    // Both the header and its samples remain pinned until WinMM releases them.
    fn submit(&mut self, samples: Pcm) -> Option<()> {
        let b = Box::into_raw(Box::new(Block {
            header: WAVEHDR::default(),
            samples,
        }));
        let h = b.cast::<WAVEHDR>();
        unsafe {
            (*h).lpData = ptr::addr_of_mut!((*b).samples).cast();
            (*h).dwBufferLength = size_of::<Pcm>() as u32;
            let code = if self.input {
                waveInPrepareHeader(self.handle, h, HEADER)
            } else {
                waveOutPrepareHeader(self.handle, h, HEADER)
            };
            if code != 0 {
                drop(Box::from_raw(b));
                return None;
            }
            self.queue.push_back(b);
            let code = if self.input {
                waveInAddBuffer(self.handle, h, HEADER)
            } else {
                waveOutWrite(self.handle, h, HEADER)
            };
            (code == 0).then_some(())
        }
    }
    fn release(&self, b: *mut Block) -> u32 {
        unsafe {
            if self.input {
                waveInUnprepareHeader(self.handle, b.cast(), HEADER)
            } else {
                waveOutUnprepareHeader(self.handle, b.cast(), HEADER)
            }
        }
    }
    fn poll(&mut self) -> Result<Option<Pcm>, ()> {
        let Some(&b) = self.queue.front() else {
            return Ok(None);
        };
        match self.release(b) {
            WAVERR_STILLPLAYING => Ok(None),
            0 => {
                self.queue.pop_front();
                let block = unsafe { Box::from_raw(b) };
                if self.input {
                    self.submit([0; FRAME]).ok_or(())?;
                    if block.header.dwBytesRecorded != size_of::<Pcm>() as u32 {
                        return Ok(None);
                    }
                }
                Ok(Some(block.samples))
            }
            _ => Err(()),
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            if self.input {
                waveInReset(self.handle);
            } else {
                waveOutReset(self.handle);
            }
            while let Some(b) = self.queue.pop_front() {
                // Never free a buffer the OS still owns.
                if self.release(b) == 0 {
                    drop(Box::from_raw(b))
                }
            }
            if self.input {
                waveInClose(self.handle);
            } else {
                waveOutClose(self.handle);
            }
        }
    }
}

fn focused() -> bool {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        pid == std::process::id()
    }
}

fn fail(voice: &Voice, generation: u64, error: &'static str) {
    if let Ok(mut s) = voice.0.lock()
        && s.active() == Some(generation)
    {
        s.error = Some(error);
        s.mic = false;
    }
}

pub fn run(shared: Arc<Shared>, key: i32) {
    let voice = &shared.voice;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let Some(generation) = voice.0.lock().ok().and_then(|s| s.active()) else {
            continue;
        };
        let mut input: Option<Device> = None;
        let mut output: Option<Device> = None;
        let mut enc = None;
        let mut mixer = audio::Mixer::default();
        let mut last_play = Instant::now();
        // Require a new press after joining, enabling voice or switching windows.
        let mut armed = false;
        loop {
            std::thread::sleep(Duration::from_millis(8));
            let Ok(mut s) = voice.0.lock() else { break };
            if s.active() != Some(generation) {
                break;
            }
            let down = key != 0 && unsafe { GetAsyncKeyState(key) } < 0;
            let permitted = focused()
                && s.focus
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(400));
            if !permitted {
                armed = false
            } else if !down {
                armed = true
            }
            let talk = down && armed && permitted;
            s.mic = talk && input.is_some();
            drop(s);
            if !talk {
                input = None;
                enc = None;
            } else if input.is_none() {
                enc = audio::encoder();
                input = Device::open(true);
                if enc.is_none() || input.is_none() {
                    fail(voice, generation, "Microphone unavailable");
                    break;
                }
                if let Ok(mut s) = voice.0.lock() {
                    s.error = None;
                }
            } else if let (Some(dev), Some(codec)) = (&mut input, &mut enc) {
                match dev.poll() {
                    Ok(Some(samples)) => {
                        if let Some(data) = audio::encode(codec, &samples)
                            && focused()
                            && unsafe { GetAsyncKeyState(key) } < 0
                        {
                            voice.capture(generation, data)
                        }
                    }
                    Ok(None) => {}
                    Err(()) => {
                        fail(voice, generation, "Microphone error");
                        break;
                    }
                }
            }
            if let Some(dev) = &mut output {
                if dev.poll().is_err() {
                    fail(voice, generation, "Speaker error");
                    break;
                }
                if dev.queue.len() >= 2 {
                    continue;
                }
                if last_play.elapsed() > Duration::from_secs(2) {
                    output = None
                }
            }
            let packets = voice.packets(generation);
            if packets.is_empty() {
                continue;
            }
            if let Some(pcm) = mixer.mix(packets) {
                if output.is_none() {
                    output = Device::open(false)
                }
                if output.as_mut().and_then(|dev| dev.submit(pcm)).is_none() {
                    fail(voice, generation, "Speaker unavailable");
                    break;
                }
                last_play = Instant::now();
            }
        }
    }
}

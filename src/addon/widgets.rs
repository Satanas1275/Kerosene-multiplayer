//! Optional API 1.3 HUD. Kerosene owns positioning, scale, opacity and visibility.
//! Only the UI fiber calls this table. The game fiber checks NATIVE instead.
use super::{API, Ordering, api, cstring, ctx, input};
use crate::game::{self, ink};
use core::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32};

type Ctx = *mut c_void;
type Draw = unsafe extern "C" fn(Ctx, *const Frame);
#[repr(C)]
struct Desc {
    size: u32,
    id: *const c_char,
    name: *const c_char,
    help: *const c_char,
    width: f32,
    height: f32,
    anchor: u32,
    x: f32,
    y: f32,
    scale: f32,
    hz: f32,
    flags: u32,
    draw: Draw,
    user: Ctx,
}
#[repr(C)]
struct Frame {
    size: u32,
    id: u32,
    flags: u32,
    width: f32,
    height: f32,
    scale: f32,
    window_width: f32,
    window_height: f32,
    time: f64,
    dt: f64,
}
#[derive(Default)]
#[repr(C)]
struct Info {
    size: u32,
    enabled: u32,
    on_screen: u32,
    bounds: [f32; 4],
    scale: f32,
    opacity: f32,
}
#[derive(Default)]
#[repr(C)]
struct Style {
    size: u32,
    font: u32,
    points: f32,
    color: u32,
    flags: u32,
    max_width: f32,
    max_lines: u32,
    line_height: f32,
    effect_color: u32,
    effect_size: f32,
    spacing: f32,
}
#[repr(C)]
struct Table {
    prefix: [usize; 49],
    create: Option<unsafe extern "C" fn(Ctx, *const Desc) -> u32>,
    other: [usize; 4],
    info: Option<unsafe extern "C" fn(Ctx, u32, *mut Info) -> i32>,
    rect: Option<unsafe extern "C" fn(Ctx, f32, f32, f32, f32, u32)>,
    shapes: [usize; 7],
    text: Option<unsafe extern "C" fn(Ctx, f32, f32, *const c_char, *const Style)>,
}
static NATIVE: AtomicBool = AtomicBool::new(false);
static CHAT: AtomicU32 = AtomicU32::new(0);
pub(crate) fn native() -> bool {
    NATIVE.load(Ordering::Acquire)
}
fn table() -> Option<(&'static Table, Ctx)> {
    let base = api()?;
    if base.abi_minor < 3 || (base.size as usize) < size_of::<Table>() {
        return None;
    }
    let t = unsafe { API.load(Ordering::SeqCst).cast::<Table>().as_ref() }?;
    t.rect?;
    t.text?;
    t.create?;
    Some((t, ctx(base)))
}
pub(super) fn init() {
    CHAT.store(0, Ordering::Relaxed);
    let Some((api, c)) = table() else {
        NATIVE.store(false, Ordering::Release);
        return;
    };
    // Do not fall back to drawing over a hidden widget, including in clean mode.
    NATIVE.store(true, Ordering::Release);
    let make =
        |id: &CStr, name: &CStr, help: &CStr, width, height, anchor, x, y, hz, draw: Draw| {
            let desc = Desc {
                size: size_of::<Desc>() as u32,
                id: id.as_ptr(),
                name: name.as_ptr(),
                help: help.as_ptr(),
                width,
                height,
                anchor,
                x,
                y,
                scale: 1.,
                hz,
                flags: 0,
                draw,
                user: core::ptr::null_mut(),
            };
            unsafe { (api.create.unwrap())(c, &desc) }
        };
    let status = make(
        c"multi-status",
        c"Multi - Lobby",
        c"Connection, lobby, player count and server",
        720.,
        44.,
        1,
        0.,
        14.,
        5.,
        status,
    );
    let list = make(
        c"multi-players",
        c"Multi - Players",
        c"Hold the player list key to see the lobby",
        720.,
        348.,
        1,
        0.,
        66.,
        15.,
        players,
    );
    let chat = make(
        c"multi-chat",
        c"Multi - Chat",
        c"Messages, history and text entry",
        630.,
        372.,
        6,
        28.,
        -248.,
        30.,
        chat,
    );
    CHAT.store(chat, Ordering::Relaxed);
    let voice = make(
        c"multi-voice",
        c"Multi - Voice",
        c"Microphone and current speaker",
        380.,
        38.,
        6,
        28.,
        -202.,
        15.,
        voice,
    );
    if [status, list, chat, voice].contains(&0) {
        unsafe {
            super::notify(
                "Multi: check the HUD widget limit in Addon Settings. Some widgets could not start.",
            )
        };
    }
}
pub(super) fn chat_visible() -> bool {
    if !native() {
        return true;
    }
    let id = CHAT.load(Ordering::Relaxed);
    if id == 0 {
        return false;
    }
    let Some((api, c)) = table() else {
        return false;
    };
    let Some(get) = api.info else { return true };
    let mut info = Info {
        size: size_of::<Info>() as u32,
        ..Default::default()
    };
    unsafe { get(c, id, &mut info) == super::OK && info.enabled != 0 && info.opacity > 0. }
}
struct Canvas {
    t: &'static Table,
    c: Ctx,
    w: f32,
    h: f32,
    editing: bool,
}
impl Canvas {
    unsafe fn new(frame: *const Frame) -> Option<Self> {
        let f = unsafe { frame.as_ref() }?;
        let (t, c) = table()?;
        Some(Self {
            t,
            c,
            w: f.width,
            h: f.height,
            editing: f.flags & 1 != 0,
        })
    }
    fn rect(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        unsafe { (self.t.rect.unwrap())(self.c, x, y, w, h, color) }
    }
    fn panel(&self, y: f32, h: f32, accent: u32) {
        self.rect(0., y, self.w, h, 0x0B101BE0);
        self.rect(0., y, 4., h, accent);
    }
    // y is the centre of the text. Bound peer-supplied names and messages to their column.
    fn label(&self, x: f32, y: f32, width: f32, size: f32, color: u32, s: &str) {
        let style = Style {
            size: size_of::<Style>() as u32,
            points: size,
            color,
            flags: 4 | 128,
            max_width: width,
            ..Default::default()
        };
        unsafe { (self.t.text.unwrap())(self.c, x, y, cstring(s).as_ptr(), &style) }
    }
}
unsafe extern "C" fn status(_: Ctx, f: *const Frame) {
    let Some(v) = (unsafe { Canvas::new(f) }) else {
        return;
    };
    if !v.editing && !game::hud_shown() {
        return;
    }
    let s = game::shared().map(|s| s.status()).unwrap_or_default();
    let (edge, line, color) = if v.editing {
        (
            ink::ACCENT,
            "Public lobby   /   3 of 8   /   host".into(),
            ink::TEXT,
        )
    } else {
        game::status_parts(&s, s.lobby_size(|| game::shared().map_or(0, |g| g.peers().len())), game::capacity())
    };
    v.panel(0., v.h, edge);
    v.label(18., 22., 82., 19., ink::ACCENT, "MULTI");
    v.label(108., 22., 405., 19., color, &line);
    if v.editing || s.connected {
        v.label(
            526.,
            22.,
            180.,
            16.,
            ink::DIM,
            if v.editing { "Server" } else { &s.node },
        );
    }
}
unsafe extern "C" fn players(_: Ctx, f: *const Frame) {
    let Some(v) = (unsafe { Canvas::new(f) }) else {
        return;
    };
    if !v.editing && !input::players_held() {
        return;
    }
    let mut names = vec!["You".to_owned()];
    let mut connected = v.editing;
    if v.editing {
        names.extend(["Alex".into(), "Sam".into()]);
    } else if let Some(shared) = game::shared() {
        let s = shared.status();
        connected = s.connected;
        if !s.role.is_empty() {
            names[0] = format!("You   /   {}", s.role);
        }
        names.extend(shared.remote_labels(&s).into_iter().take(63).map(|(_, name)| name));
    }
    let columns = names.len().div_ceil(16);
    let rows = names.len().div_ceil(columns);
    let step = if rows > 12 { 19. } else { 25. };
    let width = (v.w - 24.) / columns as f32;
    v.panel(0., 40. + step * rows as f32, ink::ACCENT);
    v.label(
        18.,
        19.,
        350.,
        16.,
        ink::DIM,
        if connected { "IN LOBBY" } else { "NO LOBBY" },
    );
    v.label(
        v.w - 86.,
        19.,
        78.,
        16.,
        ink::TEXT,
        &format!("{} / {}", names.len(), game::capacity()),
    );
    for (i, name) in names.iter().enumerate() {
        let x = 16. + width * (i / rows) as f32;
        let y = 37. + (i % rows) as f32 * step + 0.5 * step;
        v.rect(
            x,
            y - 3.,
            6.,
            6.,
            if i == 0 { ink::ACCENT } else { ink::OK },
        );
        v.label(x + 15., y, width - 20., step.min(18.) - 1., ink::TEXT, name);
    }
}
unsafe extern "C" fn chat(_: Ctx, f: *const Frame) {
    let Some(v) = (unsafe { Canvas::new(f) }) else {
        return;
    };
    let (lines, draft) = if v.editing {
        (
            vec!["Alex: Ready?".to_owned(), "You: On my way!".into()],
            Some("Meet at the pier".to_owned()),
        )
    } else {
        let Some(shared) = game::shared() else { return };
        let draft = shared.chat.draft();
        (
            shared
                .chat
                .lines(draft.is_some() || input::expanded() == Some(true)),
            draft,
        )
    };
    let mut bottom = v.h;
    if let Some(draft) = draft {
        bottom -= 68.;
        v.panel(bottom, 68., ink::ACCENT);
        let tail: String = draft
            .chars()
            .skip(draft.chars().count().saturating_sub(28))
            .collect();
        v.label(
            16.,
            bottom + 21.,
            v.w - 32.,
            19.,
            ink::TEXT,
            &format!("> {tail}_"),
        );
        v.label(
            16.,
            bottom + 49.,
            v.w - 32.,
            15.,
            ink::ACCENT,
            &format!(
                "ENTER   Send       ESC   Cancel                 {} / 120",
                draft.chars().count()
            ),
        );
        bottom -= 6.;
    }
    if lines.is_empty() {
        return;
    }
    let lines = &lines[lines.len().saturating_sub(12)..];
    let h = 18. + 23. * lines.len() as f32;
    let top = bottom - h;
    v.panel(top, h, ink::ACCENT);
    for (i, line) in lines.iter().enumerate() {
        v.label(
            16.,
            top + 20. + 23. * i as f32,
            v.w - 32.,
            18.,
            ink::TEXT,
            line,
        );
    }
}
unsafe extern "C" fn voice(_: Ctx, f: *const Frame) {
    let Some(v) = (unsafe { Canvas::new(f) }) else {
        return;
    };
    let line = if v.editing {
        Some("VOICE   Alex".to_owned())
    } else {
        game::shared().and_then(|s| s.voice.indicator())
    };
    if let Some(line) = line {
        let color = if line.starts_with("MIC") {
            ink::OK
        } else if line.starts_with("VOICE") {
            ink::ACCENT
        } else {
            ink::WARN
        };
        v.panel(0., v.h, color);
        v.label(16., 19., v.w - 32., 18., color, &line);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_kerosene_1_3_header() {
        assert_eq!(size_of::<Desc>(), 80);
        assert_eq!(size_of::<Frame>(), 48);
        assert_eq!(size_of::<Info>(), 36);
        assert_eq!(size_of::<Style>(), 44);
        assert_eq!(std::mem::offset_of!(Table, create), 392);
        assert_eq!(std::mem::offset_of!(Table, info), 432);
        assert_eq!(std::mem::offset_of!(Table, rect), 440);
        assert_eq!(std::mem::offset_of!(Table, text), 504);
    }
}

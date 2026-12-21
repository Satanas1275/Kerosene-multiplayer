//! Optional tail of the Kerosene 1.3 API. Keep the 1.1 menu fallback intact.
use super::{API, Ordering, api, ctx, notify};
use core::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32};
type Ctx = *mut c_void;
#[repr(C)]
struct Hotkey {
    size: u32,
    id: *const c_char,
    name: *const c_char,
    description: *const c_char,
    key: u32,
    mods: u32,
    pad: u32,
    flags: u32,
    callback: Option<unsafe extern "C" fn(Ctx, u32, u32)>,
    user: Ctx,
}
#[repr(C)]
struct InputApi {
    prefix: [usize; 76],
    register: Option<unsafe extern "C" fn(Ctx, *const Hotkey) -> u32>,
    remove: usize,
    state: Option<unsafe extern "C" fn(Ctx, u32) -> u32>,
    enable: Option<unsafe extern "C" fn(Ctx, u32, i32) -> i32>,
    info: usize,
    row: Option<unsafe extern "C" fn(Ctx, u32, u32) -> u32>,
    key: Option<unsafe extern "C" fn(Ctx, u32) -> u32>,
    modifiers: usize,
    typed: Option<unsafe extern "C" fn(Ctx, *mut c_char, u32) -> u32>,
    other: [usize; 4],
    capture: Option<unsafe extern "C" fn(Ctx, u32) -> u32>,
}
static CHAT: AtomicU32 = AtomicU32::new(0);
static LIST: AtomicU32 = AtomicU32::new(0);
static STATUS: AtomicU32 = AtomicU32::new(0);
static LIST_DOWN: AtomicBool = AtomicBool::new(false);
static TALK: AtomicU32 = AtomicU32::new(0);
static HISTORY: AtomicU32 = AtomicU32::new(0);
static EXPANDED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
fn table() -> Option<(&'static InputApi, Ctx)> {
    let base = api()?;
    if base.abi_minor < 3 || (base.size as usize) < size_of::<InputApi>() {
        return None;
    }
    let ptr = API.load(Ordering::SeqCst).cast::<InputApi>();
    Some((unsafe { ptr.as_ref() }?, ctx(base)))
}
fn bind(page: u32, slot: &AtomicU32, id: &CStr, name: &CStr, help: &CStr, key: u32) {
    slot.store(0, Ordering::Relaxed);
    let Some((a, c)) = table() else { return };
    let (Some(register), Some(enable), Some(_)) = (a.register, a.enable, a.state) else {
        return;
    };
    let desc = Hotkey {
        size: size_of::<Hotkey>() as u32,
        id: id.as_ptr(),
        name: name.as_ptr(),
        description: help.as_ptr(),
        key,
        // Ctrl+H leaves F8 to Kerosene clean recording mode.
        mods: u32::from(core::ptr::eq(slot, &STATUS)),
        pad: 0,
        flags: 0,
        callback: None,
        user: core::ptr::null_mut(),
    };
    let handle = unsafe { register(c, &desc) };
    if handle != 0 {
        if let Some(row) = a.row {
            unsafe { row(c, page, handle) };
        }
        if core::ptr::eq(slot, &CHAT) || core::ptr::eq(slot, &HISTORY) {
            unsafe { enable(c, handle, 0) };
        }
        slot.store(handle, Ordering::Relaxed);
    }
}
use core::ffi::CStr;
pub(super) fn text_keys(page: u32) {
    ACTIVE.store(false, Ordering::Relaxed);
    bind(
        page,
        &CHAT,
        c"lobby-chat",
        c"Open chat",
        c"Type a message for this lobby",
        b'T' as u32,
    );
    bind(
        page,
        &HISTORY,
        c"chat-history",
        c"Chat history",
        c"Hold to read recent messages",
        0x75,
    );
}
pub(super) fn voice_key(page: u32, key: u32) {
    bind(
        page,
        &TALK,
        c"voice-talk",
        c"Push-to-talk key",
        c"Hold to speak in push-to-talk mode",
        key,
    );
}
fn held(slot: &AtomicU32) -> Option<bool> {
    let (a, c) = table()?;
    let id = slot.load(Ordering::Relaxed);
    if id == 0 {
        return Some(false);
    }
    Some(unsafe { (a.state?)(c, id) } & 1 != 0)
}
pub(super) fn display_keys(page: u32, key: u32) {
    bind(
        page,
        &STATUS,
        c"multi-toggle",
        c"Toggle status",
        c"Show or hide the lobby status",
        b'H' as u32,
    );
    bind(
        page,
        &LIST,
        c"multi-list",
        c"Player list",
        c"Hold to see the other players",
        key,
    );
}
pub(super) fn display_tick(ready: bool) {
    LIST_DOWN.store(ready && held(&LIST) == Some(true), Ordering::Relaxed);
    let id = STATUS.load(Ordering::Relaxed);
    if ready
        && id != 0
        && let Some((a, c)) = table()
        && let Some(state) = a.state
        && unsafe { state(c, id) } & 2 != 0
    {
        crate::game::toggle_status();
    }
}
pub(super) fn players_held() -> bool {
    LIST_DOWN.load(Ordering::Relaxed)
}
pub(super) fn talk() -> Option<bool> {
    held(&TALK)
}
pub(crate) fn expanded() -> Option<bool> {
    (HISTORY.load(Ordering::Relaxed) != 0).then(|| EXPANDED.load(Ordering::Relaxed))
}

// Called on Kerosene's UI fiber, including when its menu is closed.
pub(super) fn tick(chat: &crate::chat::Chat, menu: bool) -> bool {
    EXPANDED.store(!menu && held(&HISTORY) == Some(true), Ordering::Relaxed);
    let id = CHAT.load(Ordering::Relaxed);
    if id == 0 {
        return false;
    }
    let Some((a, c)) = table() else { return false };
    let (Some(state), Some(enable), Some(key), Some(typed), Some(capture)) =
        (a.state, a.enable, a.key, a.typed, a.capture)
    else {
        return false;
    };
    let active = chat.active()
        && super::widgets::chat_visible()
        && !api().is_some_and(|a| unsafe { (a.get_state)(ctx(a)) } & 2 != 0);
    if ACTIVE.swap(active, Ordering::Relaxed) != active {
        unsafe { enable(c, id, active as i32) };
        let history = HISTORY.load(Ordering::Relaxed);
        if history != 0 {
            unsafe { enable(c, history, active as i32) };
        }
    }
    if !active || menu {
        chat.cancel();
        return false;
    }
    const PRESSED: u32 = 2;
    let opening = chat.draft().is_none();
    if opening && unsafe { state(c, id) } & PRESSED == 0 {
        return false;
    }
    if chat.banned() {
        unsafe { notify("The host has blocked your text chat.") };
        return false;
    }
    if unsafe { capture(c, 1) } & 1 == 0 {
        chat.cancel();
        return false;
    }
    let mut buffer = [0u8; 256];
    let len = unsafe { typed(c, buffer.as_mut_ptr().cast(), buffer.len() as u32) } as usize;
    if opening {
        chat.begin(); // discard the opening key
    } else if unsafe { key(c, 0x1b) } & PRESSED != 0 {
        chat.cancel();
    } else {
        let text = std::str::from_utf8(&buffer[..len.min(buffer.len())]).unwrap_or("");
        chat.edit(text, unsafe { key(c, 8) } & (PRESSED | 8) != 0);
        if unsafe { key(c, 13) } & PRESSED != 0
            && let Err(reason) = chat.submit()
        {
            unsafe { notify(reason) }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_matches_kerosene_1_3() {
        assert_eq!(size_of::<Hotkey>(), 64);
        assert_eq!(std::mem::offset_of!(InputApi, register), 608);
        assert_eq!(std::mem::offset_of!(InputApi, row), 648);
        assert_eq!(std::mem::offset_of!(InputApi, key), 656);
        assert_eq!(std::mem::offset_of!(InputApi, typed), 672);
        assert_eq!(std::mem::offset_of!(InputApi, capture), 712);
    }
}

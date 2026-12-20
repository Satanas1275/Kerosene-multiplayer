use super::*;
use crate::{config::Config, game::edit_chat, voice::Mode};
use std::ptr::null_mut;

// Indices belong to the snapshot shown in the menu, even after hot-unplug.
static INPUT: Mutex<Vec<String>> = Mutex::new(Vec::new());
static OUTPUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

unsafe extern "C" fn text_enabled(_: *mut c_void, value: i32) {
    edit_chat(|cfg| cfg.chat = value != 0);
}
unsafe extern "C" fn mode(_: *mut c_void, value: i32) {
    let mode = match value {
        0 => Mode::Off,
        1 => Mode::Push,
        2 => Mode::Open,
        _ => return,
    };
    edit_chat(|cfg| cfg.voice = mode);
    if mode == Mode::Open {
        unsafe {
            notify("Open mic enabled. Everyone in the lobby can hear you when you close the menu.")
        }
    }
}
unsafe extern "C" fn device(user: *mut c_void, value: i32) {
    let input = user.is_null();
    let choices = if input { &INPUT } else { &OUTPUT };
    if let Some(name) = choices
        .lock()
        .ok()
        .and_then(|v| v.get(value as usize).cloned())
    {
        edit_chat(|cfg| {
            if input {
                cfg.voice_input = name
            } else {
                cfg.voice_output = name
            }
        });
    }
}
fn selector(api: &ApiV1, c: *mut c_void, page: Menu, input: bool, current: &str) {
    let mut names = vec![String::new()];
    names.extend(
        crate::voice::devices(input)
            .into_iter()
            .map(|(_, name)| name),
    );
    let missing = !names.iter().any(|name| name == current);
    if missing {
        names.push(current.to_owned());
    }
    let index = names.iter().position(|name| name == current).unwrap_or(0);
    let mut labels: Vec<_> = names.iter().map(|name| cstring(name)).collect();
    labels[0] = cstring("System default");
    if missing {
        labels[index] = cstring(&format!("Unavailable - {current}"));
    }
    let options: Vec<_> = labels.iter().map(|s| s.as_ptr()).collect();
    let (slot, label, user) = if input {
        (&INPUT, c"Input device", null_mut())
    } else {
        (&OUTPUT, c"Output device", core::ptr::dangling_mut())
    };
    if let Ok(mut v) = slot.lock() {
        *v = names;
    }
    unsafe {
        (api.add_list)(
            c,
            page,
            label.as_ptr(),
            c"Choose an audio device. Restart after connecting new hardware.".as_ptr(),
            options.as_ptr(),
            options.len() as u32,
            index as i32,
            device,
            user,
        );
    }
}
pub(super) fn build(api: &ApiV1, c: *mut c_void, parent: Menu, cfg: &Config) {
    unsafe {
        let page = (api.menu_create)(c, c"Chat".as_ptr());
        if page == 0 {
            return;
        }
        (api.add_link)(
            c,
            parent,
            c"Chat".as_ptr(),
            c"Messages, voice, audio devices and hotkeys.".as_ptr(),
            page,
        );
        (api.add_header)(c, page, c"Text chat".as_ptr());
        (api.add_toggle)(
            c,
            page,
            c"Text chat".as_ptr(),
            c"Send and receive lobby messages. Turning off clears history.".as_ptr(),
            cfg.chat as i32,
            text_enabled,
            null_mut(),
        );
        input::text_keys(page);
        let chat = (api.add_text_input)(
            c,
            page,
            c"Lobby chat".as_ptr(),
            c"Send a short message to everyone here.".as_ptr(),
            c"Message (short text)".as_ptr(),
            c"".as_ptr(),
            on_chat,
            null_mut(),
        );
        CHAT_ROW.store(chat as i32, Ordering::Relaxed);
        (api.add_header)(c, page, c"Voice chat".as_ptr());
        let modes = [
            c"Disabled".as_ptr(),
            c"Push to talk".as_ptr(),
            c"Open mic".as_ptr(),
        ];
        (api.add_list)(c,page,c"Voice chat".as_ptr(),c"Open mic broadcasts to the lobby during gameplay. Disabled also mutes incoming audio.".as_ptr(),modes.as_ptr(),3,cfg.voice as i32,mode,null_mut());
        input::voice_key(page, crate::config::key_code(&cfg.voice_key));
        selector(api, c, page, true, &cfg.voice_input);
        selector(api, c, page, false, &cfg.voice_output);
    }
}

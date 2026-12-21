use super::*;
use crate::{config::Config, game::edit_chat, voice::Mode};
use std::ptr::null_mut;

// Indices belong to the snapshot shown in the menu, even after hot-unplug.
static INPUT: Mutex<Vec<String>> = Mutex::new(Vec::new());
static OUTPUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

unsafe extern "C" fn text_enabled(_: *mut c_void, value: i32) {
    edit_chat(|cfg| cfg.chat = value != 0);
}
unsafe extern "C" fn proximity(_: *mut c_void, value: i32) {
    edit_chat(|cfg| cfg.voice_proximity = value != 0);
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
        (api.add_toggle)(
            c, page, c"Proximity voice".as_ptr(),
            c"Local listening only. Full volume up to 5 m, silent beyond 35 m. Others can still hear you.".as_ptr(),
            cfg.voice_proximity as i32, proximity, null_mut(),
        );
        input::voice_key(page, crate::config::key_code(&cfg.voice_key));
        selector(api, c, page, true, &cfg.voice_input);
        selector(api, c, page, false, &cfg.voice_output);
        volume_page(api, c, page);
    }
}

#[derive(Default)]
struct VolumePage {
    menu: Menu,
    since: Option<Instant>,
    labels: Vec<(String, String)>,
    first_token: usize,
}

static VOLUMES: Mutex<VolumePage> = Mutex::new(VolumePage {
    menu: 0,
    since: None,
    labels: Vec::new(),
    first_token: 1,
});

fn volume_page(api: &ApiV1, c: *mut c_void, parent: Menu) {
    if (api.size as usize) < field_end(offset_of!(ApiV1, menu_clear)) {
        return;
    }
    unsafe {
        let menu = (api.menu_create)(c, c"Player volumes".as_ptr());
        if menu == 0 {
            return;
        }
        if let Ok(mut state) = VOLUMES.lock() {
            *state = VolumePage {
                menu,
                ..Default::default()
            };
        }
        (api.add_link)(
            c,
            parent,
            c"Player volumes".as_ptr(),
            c"Adjust incoming voices for this session.".as_ptr(),
            menu,
        );
        (api.add_header)(c, menu, c"No other players".as_ptr());
    }
}

unsafe extern "C" fn set_volume(user: *mut c_void, value: i32) {
    let Some(shared) = crate::game::shared() else {
        return;
    };
    let Ok(state) = VOLUMES.lock() else { return };
    let index = (user as usize).wrapping_sub(state.first_token);
    if let Some((id, _)) = state.labels.get(index)
        && state.since == shared.status().since
    {
        shared.voice.set_volume(id, value);
    }
}

pub(super) fn refresh(api: &ApiV1, c: *mut c_void, shared: &crate::share::Shared) {
    let status = shared.status();
    let mut labels = shared.remote_labels(&status);
    labels.retain(|(id, _)| !id.is_empty());
    labels.truncate(63);
    let Ok(mut state) = VOLUMES.lock() else {
        return;
    };
    if state.menu == 0 || (state.since == status.since && state.labels == labels) {
        return;
    }
    // Never let an old callback change the volume of a new row occupant.
    state.first_token = state.first_token.wrapping_add(state.labels.len() + 1);
    state.since = status.since;
    state.labels.clone_from(&labels);
    let (page, first) = (state.menu, state.first_token);
    drop(state);
    unsafe {
        (api.menu_clear)(c, page);
        if labels.is_empty() {
            (api.add_header)(c, page, c"No other players".as_ptr());
        }
        for (i, (id, name)) in labels.iter().enumerate() {
            let label = if labels.iter().filter(|(_, n)| n == name).count() > 1 {
                let suffix: String = id
                    .chars()
                    .rev()
                    .take(6)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                format!("{name} ({suffix})")
            } else {
                name.clone()
            };
            (api.add_int)(
                c,
                page,
                cstring(&label).as_ptr(),
                c"0% mutes this player. 100% is the original volume.".as_ptr(),
                shared.voice.volume(id).into(),
                0,
                200,
                5,
                c"%d%%".as_ptr(),
                set_volume,
                first.wrapping_add(i) as *mut c_void,
            );
        }
    }
}

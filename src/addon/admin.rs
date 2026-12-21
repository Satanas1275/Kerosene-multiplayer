//! Only a node-confirmed owner can see or use the controls.
use super::*;
use crate::share::{Admin, Shared, valid_title};

#[derive(PartialEq)]
struct View {
    since: Instant,
    title: String,
    public: bool,
    code: String,
    targets: Vec<(String, String)>,
}

struct Panel {
    menu: Menu,
    link: Item,
    view: Option<View>,
    first: usize,
    confirm: Option<(usize, Instant)>,
}
static PANEL: Mutex<Option<Panel>> = Mutex::new(None);

pub(super) fn build(api: &ApiV1, c: *mut c_void, parent: Menu) {
    if (api.size as usize) < field_end(offset_of!(ApiV1, item_set_visible)) {
        return;
    }
    unsafe {
        let menu = (api.menu_create)(c, c"Host controls".as_ptr());
        if menu == 0 {
            return;
        }
        let link = (api.add_link)(
            c,
            parent,
            c"Host controls".as_ptr(),
            c"Manage this lobby without disconnecting players.".as_ptr(),
            menu,
        );
        (api.item_set_visible)(c, link, 0);
        if let Ok(mut slot) = PANEL.lock() {
            *slot = Some(Panel {
                menu,
                link,
                view: None,
                first: 1,
                confirm: None,
            });
        }
    }
}

fn submit(since: Instant, action: Admin) {
    if let Some(shared) = crate::game::shared()
        && !shared.manage(since, action)
    {
        unsafe { notify("Too many pending lobby actions.") };
    }
}

unsafe extern "C" fn rename(user: *mut c_void, value: *const c_char) {
    let title = unsafe { text_of(value) };
    if !valid_title(&title) {
        unsafe { notify("Lobby name: up to 48 printable characters.") };
        return;
    }
    let Ok(slot) = PANEL.lock() else { return };
    let Some(panel) = slot.as_ref() else { return };
    if panel.first == user as usize
        && let Some(view) = &panel.view
    {
        submit(view.since, Admin::Rename(title));
    }
}

unsafe extern "C" fn action(user: *mut c_void) {
    let token = user as usize;
    let Ok(mut slot) = PANEL.lock() else { return };
    let Some(panel) = slot.as_mut() else { return };
    let Some(view) = &panel.view else { return };
    let Some(index) = token.checked_sub(panel.first + 1) else {
        return;
    };
    if index == 0 {
        submit(view.since, Admin::Public(!view.public));
        return;
    }
    let Some((uid, name)) = view.targets.get((index - 1) / 2) else {
        return;
    };
    let ban = index % 2 == 0;
    if !panel
        .confirm
        .take()
        .is_some_and(|(previous, at)| previous == token && at.elapsed().as_secs() < 5)
    {
        panel.confirm = Some((token, Instant::now()));
        let msg = format!(
            "Select again within 5 seconds to {} {name}",
            if ban { "ban" } else { "kick" }
        );
        drop(slot);
        unsafe { notify(&msg) };
        return;
    }
    submit(
        view.since,
        if ban {
            Admin::Ban(uid.clone())
        } else {
            Admin::Kick(uid.clone())
        },
    );
}

pub(super) fn refresh(api: &ApiV1, c: *mut c_void, shared: &Shared) {
    let s = shared.status();
    let view = s
        .controls
        .as_ref()
        .filter(|ctl| ctl.owner && s.connected)
        .and_then(|ctl| {
            Some(View {
                since: s.since?,
                title: ctl.title.clone(),
                public: !s.room.is_empty(),
                code: s.code.clone(),
                targets: if ctl.host_mode {
                    shared
                        .remote_labels(&s)
                        .into_iter()
                        .filter(|(id, _)| !id.is_empty())
                        .take(63)
                        .collect()
                } else {
                    vec![]
                },
            })
        });
    let Ok(mut slot) = PANEL.lock() else { return };
    let Some(panel) = slot.as_mut() else { return };
    if panel.view == view {
        return;
    }
    panel.confirm = None;
    panel.first += 2 + panel.view.as_ref().map_or(0, |v| 2 * v.targets.len());
    let (page, link, first) = (panel.menu, panel.link, panel.first);
    panel.view = view;
    let Some(view) = &panel.view else {
        drop(slot);
        unsafe {
            (api.item_set_visible)(c, link, 0);
            (api.menu_clear)(c, page);
        }
        return;
    };
    let title = cstring(&view.title);
    let status = cstring(&if view.public {
        "Public lobby".into()
    } else {
        format!("Private lobby   {}", view.code)
    });
    let public = view.public;
    let targets = view.targets.clone();
    drop(slot);
    unsafe {
        (api.menu_clear)(c, page);
        (api.item_set_visible)(c, link, 1);
        (api.add_header)(c, page, status.as_ptr());
        (api.add_text_input)(
            c,
            page,
            c"Rename lobby".as_ptr(),
            c"Update the name without leaving.".as_ptr(),
            c"Up to 48 characters".as_ptr(),
            title.as_ptr(),
            rename,
            first as *mut c_void,
        );
        let (label, hint) = if public {
            (
                c"Make private",
                c"Keep everyone here and generate a new invitation code.",
            )
        } else {
            (
                c"Make public",
                c"Keep everyone here, list this lobby and invalidate its code.",
            )
        };
        (api.add_action)(
            c,
            page,
            label.as_ptr(),
            hint.as_ptr(),
            action,
            (first + 1) as *mut c_void,
        );
        for (i, (uid, name)) in targets.iter().enumerate() {
            let suffix: String = uid
                .chars()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            for (j, (verb, help)) in [
                (
                    "Kick",
                    c"Select twice to remove this player. They can rejoin.",
                ),
                (
                    "Ban",
                    c"Select twice to ban this ID. Anonymous IDs change on reconnect. No unban.",
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let label = cstring(&format!("{verb}  {name}  ({suffix})"));
                (api.add_action)(
                    c,
                    page,
                    label.as_ptr(),
                    help.as_ptr(),
                    action,
                    (first + 2 + 2 * i + j) as *mut c_void,
                );
            }
        }
    }
}

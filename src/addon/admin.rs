//! Only a node-confirmed owner can see or use the controls.
use super::*;
use crate::share::{Admin, Shared, valid_title};

#[derive(PartialEq)]
struct View {
    since: Instant,
    title: String,
    public: bool,
    code: String,
    rows: Vec<(String, Admin)>,
    offset: usize,
    more: bool,
}

struct Panel {
    menu: Menu,
    link: Item,
    view: Option<View>,
    first: usize,
    confirm: Option<(usize, Instant)>,
    offset: usize,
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
                offset: 0,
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
    if index == 1 || index == 2 {
        panel.offset = if index == 1 {
            view.offset.saturating_sub(PAGE)
        } else {
            view.offset + PAGE
        };
        return;
    }
    let Some((label, command)) = view.rows.get(index - 3) else {
        return;
    };
    if !panel
        .confirm
        .take()
        .is_some_and(|(previous, at)| previous == token && at.elapsed().as_secs() < 5)
    {
        panel.confirm = Some((token, Instant::now()));
        let msg = format!("Select again within 5 seconds to confirm: {label}");
        drop(slot);
        unsafe { notify(&msg) };
        return;
    }
    submit(view.since, command.clone());
}

const PAGE: usize = 15;
fn rows(
    shared: &Shared,
    s: &crate::share::Status,
    ctl: &crate::share::Controls,
    offset: usize,
) -> (Vec<(String, Admin)>, usize, bool) {
    if !ctl.host_mode {
        return (vec![], 0, false);
    }
    let mut items = vec![];
    for (id, name) in shared
        .remote_labels(s)
        .into_iter()
        .filter(|(id, _)| !id.is_empty())
        .take(63)
    {
        items.push(("Kick", Admin::Kick(id.clone()), id.clone(), name.clone()));
        items.push(("Ban", Admin::Ban(id.clone()), id.clone(), name.clone()));
        if ctl.voice_v1 && ctl.moderation && !ctl.bans.voice.iter().any(|(uid, _)| uid == &id) {
            items.push((
                "Mute mic",
                Admin::BanVoice(id.clone()),
                id.clone(),
                name.clone(),
            ));
        }
        if ctl.chat_v1 && ctl.moderation && !ctl.bans.chat.iter().any(|(uid, _)| uid == &id) {
            items.push(("Block chat", Admin::BanChat(id.clone()), id, name));
        }
    }
    let total = items.len() + ctl.bans.voice.len() + ctl.bans.chat.len() + ctl.bans.players.len();
    let offset = offset.min(total.saturating_sub(1) / PAGE * PAGE);
    let list = items
        .into_iter()
        .chain(ctl.bans.voice.iter().map(|(id, name)| {
            (
                "Restore mic",
                Admin::UnbanVoice(id.clone()),
                id.clone(),
                name.clone(),
            )
        }))
        .chain(ctl.bans.chat.iter().map(|(id, name)| {
            (
                "Restore chat",
                Admin::UnbanChat(id.clone()),
                id.clone(),
                name.clone(),
            )
        }))
        .chain(
            ctl.bans
                .players
                .iter()
                .map(|(id, name)| ("Unban", Admin::Unban(id.clone()), id.clone(), name.clone())),
        )
        .skip(offset)
        .take(PAGE)
        .map(|(verb, cmd, id, name)| {
            let suffix: String = id
                .chars()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            (format!("{verb}  {name}  ({suffix})"), cmd)
        })
        .collect();
    (list, offset, offset + PAGE < total)
}

pub(super) fn refresh(api: &ApiV1, c: *mut c_void, shared: &Shared) {
    let s = shared.status();
    let Ok(mut slot) = PANEL.lock() else { return };
    let Some(panel) = slot.as_mut() else { return };
    if panel.view.as_ref().map(|v| v.since) != s.since {
        panel.offset = 0;
    }
    let view = s
        .controls
        .as_ref()
        .filter(|ctl| ctl.owner && s.connected)
        .and_then(|ctl| {
            let (rows, offset, more) = rows(shared, &s, ctl, panel.offset);
            panel.offset = offset;
            Some(View {
                since: s.since?,
                title: ctl.title.clone(),
                public: !s.room.is_empty(),
                code: s.code.clone(),
                rows,
                offset,
                more,
            })
        });
    if panel.view == view {
        return;
    }
    panel.confirm = None;
    panel.first += 4 + panel.view.as_ref().map_or(0, |v| v.rows.len());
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
    let (rows, offset, more) = (view.rows.clone(), view.offset, view.more);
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
        if offset > 0 {
            (api.add_action)(
                c,
                page,
                c"Previous page".as_ptr(),
                c"Earlier moderation actions.".as_ptr(),
                action,
                (first + 2) as *mut c_void,
            );
        }
        for (i, (label, cmd)) in rows.iter().enumerate() {
            let help = match cmd {
                Admin::Kick(_) => c"Select twice to remove this player. They may rejoin.",
                Admin::Ban(_) => c"Select twice to ban this ID from the lobby.",
                Admin::BanVoice(_) => c"Select twice to stop this player speaking to the lobby. They can still listen.",
                Admin::UnbanVoice(_) => c"Select twice to allow this player to speak again.",
                Admin::BanChat(_) => {
                    c"Select twice to block writing in chat. Voice and gameplay are unaffected."
                }
                Admin::UnbanChat(_) => c"Select twice to allow this player to write again.",
                Admin::Unban(_) => c"Select twice to allow this ID to rejoin.",
                _ => continue,
            };
            (api.add_action)(
                c,
                page,
                cstring(label).as_ptr(),
                help.as_ptr(),
                action,
                (first + 4 + i) as *mut c_void,
            );
        }
        if more {
            (api.add_action)(
                c,
                page,
                c"Next page".as_ptr(),
                c"More players and bans.".as_ptr(),
                action,
                (first + 3) as *mut c_void,
            );
        }
    }
}

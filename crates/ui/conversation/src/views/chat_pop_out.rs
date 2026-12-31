use std::collections::HashMap;

use crate::i18n::tr;
use app_ui_kit::layout::ISLAND_GAP;
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::app_hooks::{PopOutTarget, main_window};
use super::conversation::{ConversationView, RecapStart, hosted_conversation, user_active};
use super::image_viewer_host::ImageViewerHost;
use crate::app_state::{AppState, Selection, selection_for_or_store, selection_title};
use crate::theme;
use crate::window_corners::WindowCorners as _;

pub fn pop_in_tooltip() -> String {
    tr("chat_pop_out.pop_in")
}
const CHAT_WINDOW_SIZE: (f32, f32) = (760., 820.);
const CHAT_WINDOW_MIN_SIZE: (f32, f32) = (420., 480.);

/// Keyed by org too: every org has its own notes chat under the same id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PoppedOut {
    org: EntityId,
    target: PopOutTarget,
}

#[derive(Default)]
struct ChatPopOuts {
    windows: HashMap<PoppedOut, (AnyWindowHandle, WeakEntity<ChatPopOutView>)>,
    opening: Vec<PoppedOut>,
    /// By org and the message of the recording.
    recaps: HashMap<(EntityId, String), (AnyWindowHandle, WeakEntity<ChatPopOutView>)>,
    /// By org, until the chat exists. One whose chat has a window already stays here.
    new_chats: Vec<(EntityId, (AnyWindowHandle, WeakEntity<ChatPopOutView>))>,
}

impl Global for ChatPopOuts {}

pub struct ChatPopOutView {
    conversation: Entity<ConversationView>,
    image_viewer: Entity<ImageViewerHost>,
    focus: FocusHandle,
}

impl ChatPopOutView {
    fn new(
        app: Entity<AppState>,
        target: PopOutTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let selection = selection_of(&app, &target.conversation_id, cx);
        let thread_root = target.thread_root;
        let shown = app.clone();
        let conversation =
            cx.new(|cx| ConversationView::popped_out(shown, selection, thread_root, window, cx));
        Self::hosting(app, conversation, window, cx)
    }

    fn hosting(
        app: Entity<AppState>,
        conversation: Entity<ConversationView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let handle = window.window_handle();
        let closing = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let closes = closing.update(cx, |view, cx| {
                let closes = view
                    .conversation
                    .update(cx, |conversation, cx| conversation.may_close(cx));
                if !closes {
                    // It covers the bar that says why the window stays.
                    view.image_viewer
                        .update(cx, |viewer, cx| viewer.close_open(window, cx));
                }
                closes
            });
            if closes.unwrap_or(true) {
                forget(handle, cx);
                return true;
            }
            // Closed from the taskbar it can be behind others or minimized.
            window.activate_window();
            false
        });
        // after the viewer closes, focus comes back here so keys keep working
        let focus = cx.focus_handle();
        let viewer_focus = Some(focus.clone());
        let image_viewer = cx.new(|cx| ImageViewerHost::new(app, viewer_focus, false, window, cx));
        ChatPopOutView {
            conversation,
            image_viewer,
            focus,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn conversation(&self) -> &Entity<ConversationView> {
        &self.conversation
    }
}

impl Render for ChatPopOutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("chat-pop-out")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .p(px(ISLAND_GAP))
            .bg(theme::background())
            .window_corners(window, cx)
            .child(hosted_conversation(self.conversation.clone(), cx))
            .child(self.image_viewer.clone())
    }
}

fn forget(handle: AnyWindowHandle, cx: &mut App) {
    if cx.has_global::<ChatPopOuts>() {
        let pop_outs = cx.global_mut::<ChatPopOuts>();
        pop_outs.windows.retain(|_, (window, _)| *window != handle);
        pop_outs.recaps.retain(|_, (window, _)| *window != handle);
        pop_outs
            .new_chats
            .retain(|(_, (window, _))| *window != handle);
    }
}

pub(super) fn rekey_window(app: &Entity<AppState>, old_id: &str, new_id: &str, cx: &mut App) {
    if cx.has_global::<ChatPopOuts>() {
        let windows = &mut cx.global_mut::<ChatPopOuts>().windows;
        let whole = |id: &str| PoppedOut {
            org: app.entity_id(),
            target: PopOutTarget {
                conversation_id: id.to_owned(),
                thread_root: None,
            },
        };
        if let Some(handle) = windows.remove(&whole(old_id)) {
            windows.entry(whole(new_id)).or_insert(handle);
        }
    }
}

/// Closes the chat windows of an org the app stops. What is typed there is saved as a draft. A
/// window with something no draft holds, such as a file or a reply under a post, stays open.
pub fn close_windows_of(app: &Entity<AppState>, cx: &mut App) {
    let Some(pop_outs) = cx.try_global::<ChatPopOuts>() else {
        return;
    };
    let org = app.entity_id();
    let of_org = pop_outs.windows.iter().filter(|(key, _)| key.org == org);
    let recaps = pop_outs.recaps.iter().filter(|((of, _), _)| *of == org);
    let new_chats = pop_outs.new_chats.iter().filter(|(of, _)| *of == org);
    let windows: Vec<_> = (of_org.map(|(_, window)| window.clone()))
        .chain(recaps.map(|(_, window)| window.clone()))
        .chain(new_chats.map(|(_, window)| window.clone()))
        .collect();
    // The views read the org's state, which can be updating here.
    cx.defer(move |cx| {
        for (window, view) in windows {
            let saved = view.update(cx, |view, cx| {
                view.conversation
                    .update(cx, |conversation, cx| conversation.save_all_typed(cx))
            });
            if !saved.unwrap_or(true) {
                continue;
            }
            forget(window, cx);
            window
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
    });
}

/// What the chat window in front shows, while somebody is at the computer.
pub fn active_target(app: &Entity<AppState>, cx: &mut App) -> Option<PopOutTarget> {
    if !user_active(cx) {
        return None;
    }
    let active = cx.active_window()?;
    let org = app.entity_id();
    let is_active = |window: &AnyWindowHandle| window.window_id() == active.window_id();
    let pop_outs = cx.try_global::<ChatPopOuts>()?;
    let of_chat = (pop_outs.windows.iter())
        .find(|(key, (window, _))| key.org == org && is_active(window))
        .map(|(key, _)| key.target.clone());
    of_chat.or_else(|| {
        let (_, (_, view)) = (pop_outs.new_chats.iter())
            .find(|(of, (window, _))| *of == org && is_active(window))?;
        let view = view.upgrade()?;
        Some(PopOutTarget {
            conversation_id: view.read(cx).conversation.read(cx).conversation_id()?,
            thread_root: None,
        })
    })
}

fn selection_of(app: &Entity<AppState>, conversation_id: &str, cx: &App) -> Selection {
    let state = app.read(cx);
    selection_for_or_store(&state.sidebar, &state.store, conversation_id)
        .unwrap_or_else(|| Selection::Chat(conversation_id.to_owned()))
}

/// Chats of two orgs can look alike, so the window of a guest org names it.
fn window_title(state: &AppState, selection: &Selection) -> String {
    with_guest_org(state, selection_title(&state.sidebar, selection))
}

fn with_guest_org(state: &AppState, title: String) -> String {
    match state.orgs.active_guest() {
        Some(org) => format!("{title} | {}", org.name),
        None => title,
    }
}

pub fn pop_out(app: &Entity<AppState>, target: &PopOutTarget, cx: &mut App) {
    let key = PoppedOut {
        org: app.entity_id(),
        target: target.clone(),
    };
    let pop_outs = cx.default_global::<ChatPopOuts>();
    if pop_outs.opening.contains(&key) {
        return;
    }
    if let Some(handle) = pop_outs.windows.get(&key).map(|(window, _)| *window) {
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            if target.thread_root.is_none() {
                app.update(cx, |state, cx| {
                    state.read_kept_unread(&target.conversation_id, cx)
                });
            }
            return;
        }
        cx.global_mut::<ChatPopOuts>().windows.remove(&key);
    }
    cx.global_mut::<ChatPopOuts>().opening.push(key.clone());
    let selection = selection_of(app, &target.conversation_id, cx);
    let options = window_options(window_title(app.read(cx), &selection), cx);
    let (app, target) = (app.clone(), target.clone());
    // open_window draws right away, and the conversation view reads the app entity while rendering.
    cx.defer(move |cx| {
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| ChatPopOutView::new(app, target, window, cx))
        });
        let pop_outs = cx.global_mut::<ChatPopOuts>();
        pop_outs.opening.retain(|opening| opening != &key);
        if let Ok((handle, view)) = opened {
            pop_outs.windows.insert(key, (handle, view.downgrade()));
        }
    });
}

/// A new chat in a window of its own. Each call opens another one.
pub fn pop_out_new_chat(app: &Entity<AppState>, cx: &mut App) {
    let app = app.clone();
    cx.defer(move |cx| {
        let title = with_guest_org(app.read(cx), tr("sidebar.new_chat"));
        let options = window_options(title, cx);
        let org = app.entity_id();
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let shown = app.clone();
            let new_chat = cx.new(|cx| ConversationView::new_chat_window(shown, window, cx));
            cx.new(|cx| ChatPopOutView::hosting(app, new_chat, window, cx))
        });
        if let Ok((handle, view)) = opened {
            let new_chats = &mut cx.default_global::<ChatPopOuts>().new_chats;
            new_chats.push((org, (handle, view.downgrade())));
        }
    });
}

/// From now on the window of a new chat is the one of `chat`, unless that has one already.
pub(super) fn new_chat_became(
    app: &Entity<AppState>,
    chat: &Selection,
    window: &mut Window,
    cx: &mut App,
) {
    window.set_window_title(&window_title(app.read(cx), chat));
    let key = PoppedOut {
        org: app.entity_id(),
        target: PopOutTarget {
            conversation_id: chat.conversation_id().to_owned(),
            thread_root: None,
        },
    };
    let handle = window.window_handle();
    let pop_outs = cx.default_global::<ChatPopOuts>();
    let place = (pop_outs.new_chats.iter()).position(|(_, (window, _))| *window == handle);
    if let Some(place) = place
        && !pop_outs.windows.contains_key(&key)
    {
        let (_, opened) = pop_outs.new_chats.remove(place);
        pop_outs.windows.insert(key, opened);
    }
}

/// The recap of a meeting in a window of its own, or that window to the front.
pub(super) fn pop_out_recap(app: &Entity<AppState>, start: RecapStart, cx: &mut App) {
    let key = (app.entity_id(), start.message_id().to_owned());
    let app = app.clone();
    cx.defer(move |cx| {
        let open = cx.default_global::<ChatPopOuts>().recaps.get(&key);
        if let Some((handle, view)) = open.cloned()
            && (handle.update(cx, |_, window, _| window.activate_window())).is_ok()
        {
            view.update(cx, |view, cx| {
                view.conversation
                    .update(cx, |recap, cx| recap.show_recap_of(&key.1, cx))
            })
            .ok();
            return;
        }
        let chat = Selection::Chat(start.chat_id.clone());
        let options = window_options(window_title(app.read(cx), &chat), cx);
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let shown = app.clone();
            let recap = cx.new(|cx| ConversationView::recap_window(shown, start, window, cx));
            cx.new(|cx| ChatPopOutView::hosting(app, recap, window, cx))
        });
        if let Ok((handle, view)) = opened {
            let recaps = &mut cx.global_mut::<ChatPopOuts>().recaps;
            recaps.insert(key, (handle, view.downgrade()));
        }
    });
}

fn window_options(title: String, cx: &mut App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(CHAT_WINDOW_SIZE.0), px(CHAT_WINDOW_SIZE.1)),
            cx,
        ))),
        window_min_size: Some(size(px(CHAT_WINDOW_MIN_SIZE.0), px(CHAT_WINDOW_MIN_SIZE.1))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub(super) fn activate_main_window(cx: &mut App) {
    if let Some(main_window) = main_window(cx) {
        main_window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
    }
}

pub fn return_to_main_window(
    app: &Entity<AppState>,
    selection: Selection,
    thread_root: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    forget(window.window_handle(), cx);
    app.update(cx, |state, cx| match thread_root {
        Some(root) => state.jump_to_message(selection, root, cx),
        None => state.show_conversation(selection, cx),
    });
    activate_main_window(cx);
    window.remove_window();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use app_base::orgs::Org;

    use gpui_kit::{AppContext as _, TestAppContext};

    use super::{PopOutTarget, pop_out, window_title};
    use crate::app_state::{AppState, Mode, Selection};

    #[test]
    fn the_window_of_a_guest_org_names_it() {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, Mode::default());
        let org = |id: &str, name: &str, guest| Org {
            id: id.into(),
            name: name.into(),
            guest,
            member: false,
        };
        let home = org("home", "Contoso", false);
        let guest = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
        state.orgs.list = vec![home.clone(), guest.clone()];
        let notes = Selection::Chat("48:notes".into());

        state.orgs.activate(&home);
        assert!(!window_title(&state, &notes).contains("Contoso"));
        state.orgs.activate(&guest);
        assert!(window_title(&state, &notes).ends_with(" | Fabrikam"));
    }

    #[gpui_kit::test]
    fn a_chat_marked_as_unread_is_read_when_it_opens_in_its_own_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let chat = "demo-chat-mara";
        let is_unread = || store.chat(chat).unwrap().unwrap().unread;
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store.clone(), mode));
            app.update(cx, |state, cx| {
                state.reload_sidebar(cx);
                state.mark_chat_unread(chat, cx);
            });
            app
        });
        assert!(is_unread());

        let target = PopOutTarget {
            conversation_id: chat.into(),
            thread_root: None,
        };
        cx.update(|cx| pop_out(&app, &target, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let window = cx.windows()[0];
            window.update(cx, |_, window, _| window.activate_window())
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!is_unread());

        cx.update(|cx| app.update(cx, |state, cx| state.mark_chat_unread(chat, cx)));
        cx.run_until_parked();
        assert!(is_unread(), "marked while its window is open");
        cx.update(|cx| pop_out(&app, &target, cx));
        assert!(!is_unread(), "opened again");
    }
}

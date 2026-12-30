//! Experimental Android entrypoint for Rusty Teams Mobile (Part of #791).
//!
//! Renders a native GPUI Mobile (Vulkan / wgpu) app with:
//! - Shared core crate linkage (`session`, `chatsvc`, `store`, `teams-core`)
//! - Embedded desktop Material Symbols SVGs + Rusty Teams logo
//! - **Chats list** with circular avatars & clean preview truncation
//! - Full-screen **Conversation view** (hides bottom nav bar when a chat is open)
//! - Interactive **Message composer** backed by `GpuiInputActivity` soft keyboard
//! - **Activity** feed and **Settings** tabs

#[cfg(target_os = "android")]
extern crate gpui_mobile;

use std::borrow::Cow;

use gpui::{
    App, AssetSource, Context, Result, SharedString, Window, div, img, prelude::*, px, rgb, svg,
};

#[cfg(target_os = "android")]
use gpui::{Application, KeyDownEvent, WindowOptions};
#[cfg(target_os = "android")]
use gpui_mobile::android::jni;

struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
            "icons/chats.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/chat_bubble.svg"
            )),
            "icons/chats_fill.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/chat_bubble_fill.svg"
            )),
            "icons/activity.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/notifications.svg"
            )),
            "icons/activity_fill.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/notifications_fill.svg"
            )),
            "icons/settings.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/settings.svg"
            )),
            "icons/logo.png" => Some(include_bytes!(
                "../../../crates/app/assets/icon/teams-fast-256.png"
            )),
            _ => None,
        };
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(vec![
            "icons/chats.svg".into(),
            "icons/chats_fill.svg".into(),
            "icons/activity.svg".into(),
            "icons/activity_fill.svg".into(),
            "icons/settings.svg".into(),
            "icons/logo.png".into(),
        ])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MobileTab {
    Chats,
    Activity,
    Settings,
}

impl MobileTab {
    fn icon(self, selected: bool) -> &'static str {
        match (self, selected) {
            (Self::Chats, true) => "icons/chats_fill.svg",
            (Self::Chats, false) => "icons/chats.svg",
            (Self::Activity, true) => "icons/activity_fill.svg",
            (Self::Activity, false) => "icons/activity.svg",
            (Self::Settings, _) => "icons/settings.svg",
        }
    }
}

#[derive(Clone)]
struct DemoMessage {
    sender: &'static str,
    text: String,
    time: &'static str,
    own: bool,
}

#[derive(Clone)]
struct DemoChat {
    id: &'static str,
    title: &'static str,
    initials: &'static str,
    color: u32,
    unread: bool,
    messages: Vec<DemoMessage>,
}

struct DemoActivity {
    title: &'static str,
    detail: &'static str,
    time: &'static str,
}

struct MobileShell {
    active_tab: MobileTab,
    open_chat: Option<usize>,
    chats: Vec<DemoChat>,
    activities: Vec<DemoActivity>,
    draft: String,
    keyboard_open: bool,
    core_status: &'static str,
}

impl MobileShell {
    fn new() -> Self {
        let _ = std::any::type_name::<teams_core::ChatSection>();
        let _ = std::any::type_name::<session::Session>();
        let _ = std::any::type_name::<store::Store>();
        let _ = std::any::type_name::<chatsvc::Error>();

        Self {
            active_tab: MobileTab::Chats,
            open_chat: None,
            draft: String::new(),
            keyboard_open: false,
            core_status: "session · chatsvc · store · teams-core linked",
            chats: vec![
                DemoChat {
                    id: "release-planning",
                    title: "Release planning",
                    initials: "RP",
                    color: 0xC45C2E,
                    unread: true,
                    messages: vec![
                        DemoMessage {
                            sender: "Mara Lindqvist",
                            text: "Android prototype is rendering smoothly on Vulkan!".into(),
                            time: "1:38 PM",
                            own: false,
                        },
                        DemoMessage {
                            sender: "You",
                            text: "Yep! Shared core crates are linked now too.".into(),
                            time: "1:40 PM",
                            own: true,
                        },
                        DemoMessage {
                            sender: "Jonas Ortega",
                            text: "Try tapping the message box below to test the IME.".into(),
                            time: "1:42 PM",
                            own: false,
                        },
                    ],
                },
                DemoChat {
                    id: "mobile-wg",
                    title: "Mobile prototype",
                    initials: "MP",
                    color: 0x3B6EA5,
                    unread: true,
                    messages: vec![DemoMessage {
                        sender: "Priya Nair",
                        text: "GpuiInputActivity handles Android InputConnection.".into(),
                        time: "12:15 PM",
                        own: false,
                    }],
                },
                DemoChat {
                    id: "notes",
                    title: "Saved notes (You)",
                    initials: "YN",
                    color: 0x4A7C59,
                    unread: false,
                    messages: vec![DemoMessage {
                        sender: "You",
                        text: "Next: Microsoft OAuth sign-in & live personal/work sync.".into(),
                        time: "Yesterday",
                        own: true,
                    }],
                },
            ],
            activities: vec![
                DemoActivity {
                    title: "Mara Lindqvist mentioned you",
                    detail: "Release planning · Android prototype is rendering smoothly...",
                    time: "1:38 PM",
                },
                DemoActivity {
                    title: "Jonas Ortega replied to your message",
                    detail: "Release planning · Try tapping the message box below...",
                    time: "1:42 PM",
                },
                DemoActivity {
                    title: "Priya Nair reacted with thumbs up",
                    detail: "Mobile prototype · Shared Rust crates linked",
                    time: "12:15 PM",
                },
            ],
        }
    }

    fn select_tab(&mut self, tab: MobileTab, cx: &mut Context<Self>) {
        self.active_tab = tab;
        if tab != MobileTab::Chats {
            self.open_chat = None;
            self.close_keyboard();
        }
        cx.notify();
    }

    fn open_chat(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(chat) = self.chats.get_mut(index) {
            chat.unread = false;
        }
        self.open_chat = Some(index);
        cx.notify();
    }

    fn close_chat(&mut self, cx: &mut Context<Self>) {
        self.open_chat = None;
        self.close_keyboard();
        cx.notify();
    }

    fn open_keyboard(&mut self, cx: &mut Context<Self>) {
        self.keyboard_open = true;
        #[cfg(target_os = "android")]
        jni::show_keyboard_android(gpui_mobile::KeyboardType::Default);
        cx.notify();
    }

    fn close_keyboard(&mut self) {
        self.keyboard_open = false;
        #[cfg(target_os = "android")]
        jni::hide_keyboard_android();
    }

    fn send_message(&mut self, cx: &mut Context<Self>) {
        let text = self.draft.trim().to_owned();
        if text.is_empty() {
            return;
        }
        if let Some(index) = self.open_chat
            && let Some(chat) = self.chats.get_mut(index)
        {
            chat.messages.push(DemoMessage {
                sender: "You",
                text,
                time: "Now",
                own: true,
            });
            self.draft.clear();
            cx.notify();
        }
    }

    #[cfg(target_os = "android")]
    fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.open_chat.is_none() {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "backspace" => {
                self.draft.pop();
                cx.notify();
            }
            "enter" => {
                self.send_message(cx);
            }
            "escape" => {
                self.close_keyboard();
                cx.notify();
            }
            _ => {
                if let Some(key_char) = &event.keystroke.key_char {
                    self.draft.push_str(key_char);
                    cx.notify();
                } else if key.chars().count() == 1 {
                    self.draft.push_str(key);
                    cx.notify();
                }
            }
        }
    }
}

fn tab_button(
    label: &'static str,
    selected: bool,
    cx: &mut Context<MobileShell>,
    tab: MobileTab,
) -> impl IntoElement {
    let bg = if selected { 0x3A261A } else { 0x1F1F22 };
    let fg = if selected { 0xF58A4B } else { 0xB4B4BC };
    div()
        .id(label)
        .flex_1()
        .py(px(8.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .rounded(px(12.))
        .bg(rgb(bg))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_tab(tab, cx);
        }))
        .child(
            svg()
                .path(tab.icon(selected))
                .size(px(22.))
                .text_color(rgb(fg)),
        )
        .child(div().text_size(px(12.)).text_color(rgb(fg)).child(label))
}

impl Render for MobileShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header_title = if let Some(index) = self.open_chat {
            self.chats[index].title
        } else {
            match self.active_tab {
                MobileTab::Chats => "Chats",
                MobileTab::Activity => "Activity",
                MobileTab::Settings => "Settings",
            }
        };

        let header = div()
            .w_full()
            .pt(px(50.))
            .pb(px(14.))
            .px(px(16.))
            .bg(rgb(0x1F1F22))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .when(self.open_chat.is_some(), |row| {
                let chat_index = self.open_chat.unwrap();
                let chat = &self.chats[chat_index];
                row.child(
                    div()
                        .id("back-button")
                        .px(px(10.))
                        .py(px(6.))
                        .flex_none()
                        .rounded(px(8.))
                        .bg(rgb(0x2D2D32))
                        .text_color(rgb(0xF58A4B))
                        .text_size(px(15.))
                        .on_click(cx.listener(|this, _, _, cx| this.close_chat(cx)))
                        .child("‹ Back"),
                )
                .child(
                    div()
                        .size(px(36.))
                        .flex_none()
                        .rounded(px(18.))
                        .bg(rgb(chat.color))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(0xFFFFFF))
                        .text_size(px(13.))
                        .child(chat.initials),
                )
            })
            .when(self.open_chat.is_none(), |row| {
                row.child(
                    img("icons/logo.png")
                        .size(px(36.))
                        .flex_none()
                        .rounded(px(9.)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(19.))
                            .text_color(rgb(0xF2F2F5))
                            .truncate()
                            .child(header_title),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(0xF58A4B))
                            .child("Rusty Teams Mobile · Demo"),
                    ),
            );

        let body = if let Some(chat_index) = self.open_chat {
            let messages = self.chats[chat_index].messages.clone();
            let draft_display = if self.draft.is_empty() {
                "Type a message...".to_owned()
            } else {
                self.draft.clone()
            };
            let draft_color = if self.draft.is_empty() {
                0x888894
            } else {
                0xF2F2F5
            };
            let input_border = if self.keyboard_open {
                0xF58A4B
            } else {
                0x35353C
            };

            div()
                .flex_1()
                .w_full()
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .children(messages.into_iter().map(|message| {
                            let bubble_bg = if message.own { 0x5B3520 } else { 0x26262B };
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .when(message.own, |col| col.items_end())
                                .when(!message.own, |col| col.items_start())
                                .child(
                                    div()
                                        .max_w(px(300.))
                                        .px(px(14.))
                                        .py(px(10.))
                                        .rounded(px(14.))
                                        .bg(rgb(bubble_bg))
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(0xB4B4BE))
                                                .child(format!(
                                                    "{} · {}",
                                                    message.sender, message.time
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.))
                                                .text_color(rgb(0xF5F5F8))
                                                .child(message.text),
                                        ),
                                )
                        })),
                )
                // Full-width bottom composer bar (bottom nav bar is hidden inside a chat)
                .child(
                    div()
                        .w_full()
                        .px(px(14.))
                        .pt(px(10.))
                        .pb(px(34.))
                        .bg(rgb(0x1F1F22))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .id("composer-input")
                                .flex_1()
                                .min_w_0()
                                .px(px(14.))
                                .py(px(11.))
                                .rounded(px(22.))
                                .bg(rgb(0x28282D))
                                .border_1()
                                .border_color(rgb(input_border))
                                .text_size(px(15.))
                                .text_color(rgb(draft_color))
                                .on_click(cx.listener(|this, _, _, cx| this.open_keyboard(cx)))
                                .child(draft_display),
                        )
                        .child(
                            div()
                                .id("send-button")
                                .flex_none()
                                .px(px(16.))
                                .py(px(11.))
                                .rounded(px(22.))
                                .bg(rgb(0xD96B2B))
                                .text_size(px(14.))
                                .text_color(rgb(0xFFFFFF))
                                .on_click(cx.listener(|this, _, _, cx| this.send_message(cx)))
                                .child("Send"),
                        ),
                )
        } else {
            match self.active_tab {
                MobileTab::Chats => div()
                    .flex_1()
                    .w_full()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .children(self.chats.iter().enumerate().map(|(index, chat)| {
                        let last = chat.messages.last();
                        let preview = last
                            .map(|msg| msg.text.clone())
                            .unwrap_or_else(|| "Start a conversation".to_owned());
                        let time = last.map(|msg| msg.time).unwrap_or("");
                        div()
                            .id(chat.id)
                            .w_full()
                            .px(px(14.))
                            .py(px(12.))
                            .rounded(px(14.))
                            .bg(rgb(0x232327))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(14.))
                            .on_click(cx.listener(move |this, _, _, cx| this.open_chat(index, cx)))
                            // Crisp circular avatar (never squished!)
                            .child(
                                div()
                                    .size(px(46.))
                                    .flex_none()
                                    .rounded(px(23.))
                                    .bg(rgb(chat.color))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(rgb(0xFFFFFF))
                                    .text_size(px(15.))
                                    .child(chat.initials),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(px(16.))
                                                    .text_color(rgb(0xF2F2F5))
                                                    .truncate()
                                                    .child(chat.title),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(12.))
                                                    .text_color(rgb(0x9A9AA6))
                                                    .child(time),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(10.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(px(13.))
                                                    .text_color(rgb(0xB8B8C2))
                                                    .truncate()
                                                    .child(preview),
                                            )
                                            .when(chat.unread, |row| {
                                                row.child(
                                                    div()
                                                        .size(px(9.))
                                                        .flex_none()
                                                        .rounded(px(5.))
                                                        .bg(rgb(0xF58A4B)),
                                                )
                                            }),
                                    ),
                            )
                    })),
                MobileTab::Activity => div()
                    .flex_1()
                    .w_full()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .children(self.activities.iter().map(|entry| {
                        div()
                            .w_full()
                            .p(px(14.))
                            .rounded(px(14.))
                            .bg(rgb(0x232327))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(15.))
                                            .text_color(rgb(0xF2F2F5))
                                            .truncate()
                                            .child(entry.title),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(12.))
                                            .text_color(rgb(0x9A9AA6))
                                            .child(entry.time),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(0xB8B8C2))
                                    .truncate()
                                    .child(entry.detail),
                            )
                    })),
                MobileTab::Settings => div()
                    .flex_1()
                    .w_full()
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .w_full()
                            .p(px(16.))
                            .rounded(px(14.))
                            .bg(rgb(0x232327))
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .text_color(rgb(0xFFFFFF))
                                    .child("Build Info"),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(0xB8B8C2))
                                    .child(format!("Milestone: {}", experimental_milestone())),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(0x78C890))
                                    .child(format!("● {}", self.core_status)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(0x9A9AA6))
                                    .child("SDK 37.2 · Build-Tools 37.0.0 · NDK 30"),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .p(px(16.))
                            .rounded(px(14.))
                            .bg(rgb(0x232327))
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .text_color(rgb(0xFFFFFF))
                                    .child("Next Milestone (M7)"),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(0xB8B8C2))
                                    .child("Microsoft OAuth sign-in, live sync, and SQLite persistence."),
                            ),
                    ),
            }
        };

        let root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x161618))
            .text_color(rgb(0xF2F2F5));
        #[cfg(target_os = "android")]
        let root = root.on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            this.handle_key_down(event, cx);
        }));

        // Hide the bottom tab bar while inside an open chat so the conversation
        // and composer have full screen height (matches mobile Teams).
        root.child(header)
            .child(body)
            .when(self.open_chat.is_none(), |page| {
                page.child(
                    div()
                        .w_full()
                        .px(px(14.))
                        .pt(px(8.))
                        .pb(px(30.))
                        .bg(rgb(0x1F1F22))
                        .flex()
                        .flex_row()
                        .gap(px(10.))
                        .child(tab_button(
                            "Chats",
                            self.active_tab == MobileTab::Chats,
                            cx,
                            MobileTab::Chats,
                        ))
                        .child(tab_button(
                            "Activity",
                            self.active_tab == MobileTab::Activity,
                            cx,
                            MobileTab::Activity,
                        ))
                        .child(tab_button(
                            "Settings",
                            self.active_tab == MobileTab::Settings,
                            cx,
                            MobileTab::Settings,
                        )),
                )
            })
    }
}

/// Returns the current experimental milestone identifier.
pub fn experimental_milestone() -> &'static str {
    "android-gpui-v3"
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("rusty-teams-android"),
    );
    jni::install_panic_hook();
    log::info!("android_main: initializing gpui-mobile platform");

    let _platform = jni::init_platform(&app);
    let Some(shared) = jni::shared_platform() else {
        log::error!("android_main: shared_platform() returned None");
        return;
    };

    Application::with_platform(shared.into_rc())
        .with_assets(EmbeddedAssets)
        .run(|cx: &mut App| {
            log::info!("android_main: opening Rusty Teams Mobile window");
            cx.open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| MobileShell::new())
            })
            .expect("failed to open mobile window");
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn milestone_is_non_empty() {
        assert_eq!(experimental_milestone(), "android-gpui-v3");
    }
}

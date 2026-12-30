//! Experimental Android entrypoint for Rusty Teams Mobile (Part of #791).
//!
//! Renders a native GPUI Mobile (Vulkan / wgpu) shell styled with Rusty Teams'
//! palette and tab layout while we integrate the shared logic crates
//! (`session`, `chatsvc`, `graph`, `store`, `teams-core`).

#[cfg(target_os = "android")]
extern crate gpui_mobile;

use gpui::{
    App, Context, Window, div, prelude::*, px, rgb,
};

#[cfg(target_os = "android")]
use gpui::{Application, WindowOptions};
#[cfg(target_os = "android")]
use gpui_mobile::android::jni;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MobileTab {
    Chats,
    Activity,
    Settings,
}

impl MobileTab {
    fn label(self) -> &'static str {
        match self {
            Self::Chats => "Chats",
            Self::Activity => "Activity",
            Self::Settings => "Settings",
        }
    }
}

struct MobileShell {
    active_tab: MobileTab,
    taps: usize,
}

impl MobileShell {
    fn new() -> Self {
        Self {
            active_tab: MobileTab::Chats,
            taps: 0,
        }
    }

    fn select_tab(&mut self, tab: MobileTab, cx: &mut Context<Self>) {
        self.active_tab = tab;
        self.taps += 1;
        cx.notify();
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
        .py(px(12.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(10.))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .text_size(px(15.))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_tab(tab, cx);
        }))
        .child(label)
}

impl Render for MobileShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = match self.active_tab {
            MobileTab::Chats => "Chats",
            MobileTab::Activity => "Activity",
            MobileTab::Settings => "Settings",
        };
        let detail = match self.active_tab {
            MobileTab::Chats => {
                "GPUI Mobile (Vulkan / wgpu) is running natively on Android.\nNext milestone: wire shared session, chatsvc, store, and teams-core crates."
            }
            MobileTab::Activity => {
                "Mentions, replies, and reactions feed will share the existing chatsvc/core pipeline."
            }
            MobileTab::Settings => {
                "Experimental build: android-gpui-v1\nShared Rust core across Windows, Linux, macOS, Android & iOS."
            }
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x161618))
            .text_color(rgb(0xF2F2F5))
            // Top safe-area + header
            .child(
                div()
                    .w_full()
                    .pt(px(52.))
                    .pb(px(16.))
                    .px(px(20.))
                    .bg(rgb(0x1F1F22))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .text_color(rgb(0xF2F2F5))
                                    .child(format!("Rusty Teams · {heading}")),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(0xF58A4B))
                                    .child("Experimental Android · GPUI Mobile"),
                            ),
                    ),
            )
            // Body content
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .p(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(
                        div()
                            .w_full()
                            .p(px(18.))
                            .rounded(px(14.))
                            .bg(rgb(0x232327))
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .text_color(rgb(0xFFFFFF))
                                    .child("Shared Architecture Status"),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(rgb(0xC8C8D0))
                                    .child(detail),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .p(px(18.))
                            .rounded(px(14.))
                            .bg(rgb(0x232327))
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(rgb(0xA4A4AE))
                                    .child(format!(
                                        "Active tab: {}  ·  Tab switches: {}",
                                        self.active_tab.label(),
                                        self.taps
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(0x78C890))
                                    .child("● Vulkan / wgpu surface active"),
                            ),
                    ),
            )
            // Bottom navigation bar + safe-area inset
            .child(
                div()
                    .w_full()
                    .px(px(14.))
                    .pt(px(10.))
                    .pb(px(36.))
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
    }
}

/// Returns the current experimental milestone identifier.
pub fn experimental_milestone() -> &'static str {
    "android-gpui-v1"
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

    Application::with_platform(shared.into_rc()).run(|cx: &mut App| {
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
        assert_eq!(experimental_milestone(), "android-gpui-v1");
    }
}

use std::time::Duration;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::fluent::{
    MENU_ITEM_GAP, MENU_ITEM_HEIGHT, MENU_ITEM_PADDING_X, MENU_LIST_PADDING,
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{LinkAccess, ShareRole};

use super::Composer;
use crate::i18n::tr;
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::attachment_tray::Destination;
use crate::views::widgets::symbol;

pub const LINK_ACCESS_TAG: &str = "composer/link-access";
pub const LINK_ACCESS_MENU_TAG: &str = "composer/link-access-menu";
const CHECK_DELAY: Duration = Duration::from_millis(600);
const BANNER_TINT: f32 = 0.14;
const ICON_SIZE: f32 = 16.;
const BUTTON_HEIGHT: f32 = 26.;

/// Whether the people of the chat can open the SharePoint link in the draft.
#[derive(Default)]
pub struct DraftLinkAccess {
    /// The chat and the link the answer is for.
    checked: Option<(String, String)>,
    access: LinkAccess,
    menu_open: bool,
    granting: bool,
    task: Option<Task<()>>,
}

impl DraftLinkAccess {
    pub(super) fn text(&self) -> Option<&'static str> {
        match (self.access.someone_lacks, self.access.later_people_lack) {
            (true, true) => Some("composer.link_access.now_and_later"),
            (true, false) => Some("composer.link_access.now"),
            (false, true) => Some("composer.link_access.later"),
            (false, false) => None,
        }
    }
}

impl Composer {
    pub(super) fn check_link_access(&mut self, cx: &mut Context<Self>) {
        let target = (self.editing.is_none() && self.destination(cx) == Destination::Chat)
            .then(|| teams_core::first_sharepoint_link(&self.draft.to_html()))
            .flatten()
            .and_then(|link| Some((self.conversation_id.clone()?, link)));
        if self.link.access.checked == target {
            return;
        }
        self.link.access = DraftLinkAccess {
            checked: target.clone(),
            ..Default::default()
        };
        let Some(target) = target else {
            return;
        };
        let state = self.app.read(cx);
        if state.mode.demo {
            self.link.access.access = LinkAccess {
                someone_lacks: true,
                later_people_lack: false,
                can_invite: true,
            };
            return;
        }
        let Some(engine) = state.engine.clone() else {
            return;
        };
        self.link.access.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let (chat, link) = target.clone();
            let answer =
                runtime::spawn(async move { engine.link_access(&chat, &link).await }).await;
            this.update(cx, |this, cx| match answer {
                Ok(Ok(Some(access))) if this.link.access.checked.as_ref() == Some(&target) => {
                    this.link.access.access = access;
                    cx.notify();
                }
                Ok(Err(error)) => this
                    .app
                    .read(cx)
                    .diagnostics
                    .record(format!("composer: link access not checked: {error}")),
                _ => {}
            })
            .ok();
        }));
    }

    pub(super) fn grant_link_access(&mut self, role: ShareRole, cx: &mut Context<Self>) {
        self.link.access.menu_open = false;
        cx.notify();
        let Some(target) = self.link.access.checked.clone() else {
            return;
        };
        if self.link.access.granting {
            return;
        }
        let state = self.app.read(cx);
        if state.mode.demo {
            self.link.access.access.someone_lacks = false;
            return;
        }
        let Some(engine) = state.engine.clone() else {
            return;
        };
        self.link.access.granting = true;
        // Detached: writing on or sending does not take back what the user chose.
        cx.spawn(async move |this, cx| {
            let (chat, link) = target.clone();
            let answer =
                runtime::spawn(async move { engine.grant_link_access(&chat, &link, role).await })
                    .await;
            this.update(cx, |this, cx| {
                let current = this.link.access.checked.as_ref() == Some(&target);
                if current {
                    this.link.access.granting = false;
                }
                match answer {
                    Ok(Ok(())) if current => this.link.access.access.someone_lacks = false,
                    Ok(Err(error)) => {
                        this.app
                            .read(cx)
                            .diagnostics
                            .record(format!("composer: link access not given: {error}"));
                        let denied = matches!(
                            error,
                            teams_core::Error::Graph(graph::Error::SharingDenied(_))
                        );
                        let text = if denied {
                            "attachments.not_shared"
                        } else {
                            "attachments.share_failed"
                        };
                        this.app
                            .update(cx, |state, cx| state.raise_notice(tr(text), None, cx));
                    }
                    _ => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_link_access(&self, cx: &mut Context<Self>) -> Option<Div> {
        let state = &self.link.access;
        let text = state.text()?;
        let read_only = self.app.read(cx).mode.read_only;
        let may_give = state.access.someone_lacks && state.access.can_invite && !read_only;
        let button = may_give.then(|| {
            div()
                .id("composer-link-access-manage")
                .button_named(tr("shared_tab.access_overview"))
                .flex_none()
                .h(px(BUTTON_HEIGHT))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .when(state.granting, |button| button.opacity(0.5))
                .when(!state.granting, |button| {
                    button
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::popup_hover()))
                        .on_press(cx.listener(|this, _, _, cx| {
                            this.link.access.menu_open = !this.link.access.menu_open;
                            cx.notify();
                        }))
                })
                .child(tr("shared_tab.access_overview"))
        });
        Some(
            h_flex()
                .debug_selector(|| LINK_ACCESS_TAG.into())
                .relative()
                .w_full()
                .mb(px(8.))
                .py(px(5.))
                .pl(px(12.))
                .pr(px(5.))
                .min_h(px(BUTTON_HEIGHT + 10.))
                .gap(px(8.))
                .items_center()
                .rounded(px(10.))
                .bg(theme::amber().opacity(BANNER_TINT))
                .text_size(theme::text_small())
                .text_color(theme::text())
                .child(symbol("warning", ICON_SIZE, theme::amber()))
                .child(div().flex_1().min_w_0().child(tr(text)))
                .children(button)
                .children(state.menu_open.then(|| self.render_link_access_menu(cx))),
        )
    }

    fn render_link_access_menu(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let row = |id: &'static str, text: &str, role: ShareRole| {
            div()
                .id(id)
                .button_named(tr(text))
                .min_h(MENU_ITEM_HEIGHT)
                .px(MENU_ITEM_PADDING_X)
                .flex()
                .items_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|row| row.bg(theme::popup_hover()))
                .on_press(cx.listener(move |this, _, _, cx| this.grant_link_access(role, cx)))
                .child(tr(text))
        };
        v_flex()
            .id("composer-link-access-menu")
            .debug_selector(|| LINK_ACCESS_MENU_TAG.into())
            .absolute()
            .bottom(relative(1.))
            .right_0()
            .mb(px(6.))
            .max_w(relative(1.))
            .p(MENU_LIST_PADDING)
            .gap(MENU_ITEM_GAP)
            .rounded(px(10.))
            .flyout_surface()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.link.access.menu_open = false;
                cx.notify();
            }))
            .child(row(
                "composer-link-access-view",
                "composer.link_access.can_view",
                ShareRole::Read,
            ))
            .child(row(
                "composer-link-access-edit",
                "composer.link_access.can_edit",
                ShareRole::Write,
            ))
    }
}

use app_base::open_link::open_url;
use app_base::task_dialog::sdk::{self, Effect};
use app_viewers::web_embed::Native;
use gpui_kit::*;
use state::storyline::{StorylinePage, storyline_link_with_sub_entity, storyline_page};

use super::ConversationView;
use crate::app_state::Selection;
use crate::runtime;
use crate::theme;
use crate::views::channel_tabs::ChannelPane;

struct StorylineShown {
    native: Native,
    _messages: Task<()>,
}

impl Drop for StorylineShown {
    fn drop(&mut self) {
        self.native.close();
    }
}

#[derive(Default)]
pub(super) struct StorylinePane {
    generation: u64,
    page: Option<StorylinePage>,
    pending_sub_entity: Option<String>,
    sub_entity_id: Option<String>,
    lookup_task: Option<Task<()>>,
    shown: Option<StorylineShown>,
}

impl StorylinePane {
    pub(super) fn clear_shown(&mut self) {
        self.shown = None;
    }
}

impl ConversationView {
    pub(super) fn storyline_active(&self) -> bool {
        self.pane == ChannelPane::Storyline && self.in_chat()
    }

    pub(super) fn open_storyline_with_sub_entity(
        &mut self,
        sub_entity_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.storyline.pending_sub_entity = sub_entity_id;
        if self.pane == ChannelPane::Storyline {
            self.open_storyline_pane(cx);
        } else {
            self.select_pane(ChannelPane::Storyline, cx);
        }
    }

    pub(super) fn open_storyline_pane(&mut self, cx: &mut Context<Self>) {
        let Some(Selection::Chat(chat_id)) =
            self.current.as_ref().map(|current| &current.selection)
        else {
            self.storyline.pending_sub_entity = None;
            return;
        };
        let chat_id = chat_id.clone();
        let sub_entity_id = self.storyline.pending_sub_entity.take();
        self.close_storyline();
        self.storyline.sub_entity_id = sub_entity_id.clone();
        let state = self.app.read(cx);
        if state.mode.demo {
            return;
        }
        let engine = state.engine.clone().filter(|_| state.web_pages.is_some());
        let Some((engine, person_id)) = engine.zip(state.storyline_person(&chat_id)) else {
            self.leave_storyline_for_browser(cx);
            return;
        };
        let generation = self.storyline.generation;
        let page = runtime::spawn(async move {
            storyline_page(engine, &chat_id, &person_id, sub_entity_id).await
        });
        self.storyline.lookup_task = Some(cx.spawn(async move |this, cx| {
            let page = page.await.ok().flatten();
            this.update(cx, |this, cx| {
                if generation != this.storyline.generation {
                    return;
                }
                this.storyline.lookup_task = None;
                if page.is_none() {
                    this.leave_storyline_for_browser(cx);
                }
                this.storyline.page = page;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Opens the tab in Teams web and goes back to the messages.
    fn leave_storyline_for_browser(&mut self, cx: &mut Context<Self>) {
        self.open_storyline_in_browser(cx);
        self.select_pane(ChannelPane::Posts, cx);
    }

    pub(super) fn open_storyline_in_browser(&self, cx: &mut App) {
        if let Some(Selection::Chat(chat_id)) =
            self.current.as_ref().map(|current| &current.selection)
        {
            open_url(
                cx,
                &storyline_link_with_sub_entity(chat_id, self.storyline.sub_entity_id.as_deref()),
            );
        }
    }

    pub(super) fn close_storyline(&mut self) {
        self.storyline.generation += 1;
        self.storyline.page = None;
        self.storyline.sub_entity_id = None;
        self.storyline.lookup_task = None;
        self.storyline.shown = None;
    }

    fn sync_storyline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.storyline.shown.is_some() {
            return;
        }
        let Some(StorylinePage { html, context }) = self.storyline.page.clone() else {
            return;
        };
        let profile = self.app.read(cx).web_pages.clone();
        let opened = profile.and_then(|profile| Native::open_hosted(&profile, html, window));
        let Some((native, mut messages)) = opened else {
            cx.defer_in(window, |this, _, cx| this.leave_storyline_for_browser(cx));
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            while let Some(raw) = messages.recv().await {
                let handled = sdk::handle(&raw, &context);
                let alive = this.update(cx, |this, cx| {
                    if let Some(shown) = &this.storyline.shown {
                        for directive in &handled.directives {
                            shown.native.post(directive.to_string());
                        }
                    }
                    if let Some(Effect::OpenLink(link)) = handled.effect {
                        open_url(cx, &link);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                if this.storyline_active() {
                    this.leave_storyline_for_browser(cx);
                }
            })
            .ok();
        });
        self.storyline.shown = Some(StorylineShown {
            native,
            _messages: task,
        });
    }

    pub(super) fn render_storyline(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_storyline(window, cx);
        let view = cx.entity();
        div()
            .relative()
            .size_full()
            .bg(theme::surface())
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| {
                        let covers = window.blocking_bounds_over(&hitbox);
                        let visible = !covers
                            .iter()
                            .any(|cover| cover.intersect(&bounds) == bounds);
                        if let Some(shown) = &view.read(cx).storyline.shown {
                            shown
                                .native
                                .place(bounds, &covers, window.scale_factor(), visible);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }
}

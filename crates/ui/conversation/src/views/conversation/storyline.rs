use app_base::open_link::open_url;
use app_viewers::web_embed::Native;
use gpui_kit::*;

use super::ConversationView;
use crate::app_state::Selection;
use crate::runtime;
use crate::theme;
use crate::views::channel_tabs::ChannelPane;

struct StorylineShown {
    url: String,
    native: Option<Native>,
    _new_windows: Task<()>,
}

impl Drop for StorylineShown {
    fn drop(&mut self) {
        if let Some(native) = self.native.take() {
            native.close();
        }
    }
}

#[derive(Default)]
pub(super) struct StorylinePane {
    generation: u64,
    url: Option<String>,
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

    pub(super) fn open_storyline_pane(&mut self, cx: &mut Context<Self>) {
        let Some(Selection::Chat(chat_id)) =
            self.current.as_ref().map(|current| &current.selection)
        else {
            return;
        };
        let chat_id = chat_id.clone();
        self.storyline.generation += 1;
        self.storyline.url = None;
        self.storyline.shown = None;
        self.storyline.lookup_task = None;

        let state = self.app.read(cx);
        let engine = state.engine.clone().filter(|_| !state.mode.demo);
        let Some(engine) = engine else {
            self.storyline.url = Some(state::storyline::storyline_fallback_url(&chat_id));
            cx.notify();
            return;
        };
        let generation = self.storyline.generation;
        let receiver = runtime::spawn(async move {
            state::storyline::resolve_storyline_url(&engine, &chat_id).await
        });
        let task = cx.spawn(async move |this, cx| {
            let Ok(url) = receiver.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if generation != this.storyline.generation {
                    return;
                }
                this.storyline.lookup_task = None;
                this.storyline.url = Some(url);
                cx.notify();
            })
            .ok();
        });
        self.storyline.lookup_task = Some(task);
    }

    pub(super) fn close_storyline(&mut self) {
        self.storyline.generation += 1;
        self.storyline.url = None;
        self.storyline.lookup_task = None;
        self.storyline.shown = None;
    }

    fn sync_storyline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self.storyline.url.clone() else {
            return;
        };
        if self
            .storyline
            .shown
            .as_ref()
            .is_some_and(|shown| shown.url == url)
        {
            return;
        }
        self.storyline.shown = None;
        let state = self.app.read(cx);
        if state.mode.demo {
            self.storyline.shown = Some(StorylineShown {
                url,
                native: None,
                _new_windows: Task::ready(()),
            });
            return;
        }
        let profile = state.web_pages.clone();
        let opened = profile.and_then(|profile| Native::open(&profile, &url, window));
        let Some((native, mut new_windows)) = opened else {
            self.storyline.url = None;
            let view = cx.weak_entity();
            cx.defer(move |cx| {
                open_url(cx, &url);
                view.update(cx, |this, cx| {
                    if this.storyline_active() {
                        this.select_pane(ChannelPane::Posts, cx);
                    }
                })
                .ok();
            });
            return;
        };
        let view = cx.weak_entity();
        let fallback_url = url.clone();
        let task = cx.spawn(async move |_, cx| {
            while let Some(target) = new_windows.recv().await {
                cx.update(|cx| open_url(cx, &target));
            }
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    if this.storyline_active() {
                        open_url(cx, &fallback_url);
                        this.select_pane(ChannelPane::Posts, cx);
                    }
                })
                .ok();
            });
        });
        self.storyline.shown = Some(StorylineShown {
            url,
            native: Some(native),
            _new_windows: task,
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
                        if let Some(native) = view
                            .read(cx)
                            .storyline
                            .shown
                            .as_ref()
                            .and_then(|shown| shown.native.as_ref())
                        {
                            native.place(bounds, &covers, window.scale_factor(), visible);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }
}

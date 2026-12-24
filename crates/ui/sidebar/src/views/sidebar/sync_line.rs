//! How far a longer sync is: a thin line under the header of the chat list and a few words next to
//! its title. Both lie in space that is there anyway, so nothing moves when they come and go.

use std::time::Duration;

use gpui_kit::*;

use super::SidebarView;
use crate::backend::SyncProgress;
use crate::i18n::tr_with;
use crate::theme;

const FADE: Duration = Duration::from_millis(300);
const LINE_HEIGHT: f32 = 2.;
pub const SYNC_LINE_TAG: &str = "sidebar/sync-line";
pub const SYNC_NOTE_TAG: &str = "sidebar/sync-note";

#[derive(Default)]
pub(super) struct SyncDisplay {
    /// The last one, which stays while it fades out.
    pub(super) shown: Option<SyncProgress>,
    pub(super) fading: Option<Task<()>>,
}

impl SidebarView {
    pub(super) fn follow_sync(&mut self, cx: &mut Context<Self>) {
        let progress = self.state.read(cx).sync_progress;
        if progress.is_some() {
            self.sync.shown = progress;
            self.sync.fading = None;
        } else if self.sync.shown.is_some() && self.sync.fading.is_none() {
            self.sync.fading = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FADE).await;
                this.update(cx, |this, cx| {
                    this.sync = SyncDisplay::default();
                    cx.notify();
                })
                .ok();
            }));
        }
        cx.notify();
    }

    /// The words for the title and the line for the lower edge of the header.
    pub(super) fn sync_parts(&self, cx: &App) -> Option<(AnyElement, AnyElement)> {
        let progress = self.sync.shown?;
        let words = tr_with(
            "sidebar.syncing",
            &[
                ("done", &progress.done.to_string()),
                ("total", &progress.total.to_string()),
            ],
        );
        let note = div()
            .debug_selector(|| SYNC_NOTE_TAG.into())
            .min_w_0()
            .truncate()
            .text_size(theme::text_small())
            .font_weight(FontWeight::NORMAL)
            .text_color(theme::text_muted())
            .child(words);
        let line = div()
            .debug_selector(|| SYNC_LINE_TAG.into())
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(LINE_HEIGHT))
            .bg(theme::border())
            .child(
                div()
                    .h_full()
                    .w(relative(progress.share()))
                    .bg(theme::accent()),
            );
        let fades = self.sync.fading.is_some() && !cx.reduce_motion();
        let part = |name: &'static str, part: Div| {
            if !fades {
                return part.into_any_element();
            }
            part.with_animation(name, Animation::new(FADE), |part, delta| {
                part.opacity(1. - delta)
            })
            .into_any_element()
        };
        Some((part("sync-note-fade", note), part("sync-line-fade", line)))
    }
}

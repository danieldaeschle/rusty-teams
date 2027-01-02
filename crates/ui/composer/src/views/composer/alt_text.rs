//! What a picture shows, for people who cannot see it.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{WindowExt as _, v_flex};
use gpui_kit::*;

use super::Composer;
use crate::i18n::tr;
use crate::theme;

/// As in Teams.
const MAX_CHARACTERS: usize = 240;
const DIALOG_WIDTH: f32 = 480.;

struct AltTextForm {
    text: Entity<TextareaState>,
    _subscription: Subscription,
}

impl AltTextForm {
    fn new(alt: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 6)
                .placeholder(tr("composer.alt.placeholder"))
                .default_value(alt)
        });
        let subscription = cx.subscribe_in(&text, window, |_, text, event, window, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let value = text.read(cx).value().to_string();
            if let Some((end, _)) = value.char_indices().nth(MAX_CHARACTERS) {
                let kept = value[..end].to_owned();
                text.update(cx, |text, cx| text.set_value(kept, window, cx));
            }
            cx.notify();
        });
        AltTextForm {
            text,
            _subscription: subscription,
        }
    }

    fn value(&self, cx: &App) -> String {
        self.text.read(cx).value().trim().to_owned()
    }
}

impl Render for AltTextForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let used = self.text.read(cx).value().chars().count();
        v_flex()
            .debug_selector(|| "composer/alt-text".into())
            .gap(px(8.))
            .child(
                div()
                    .text_color(theme::text_soft())
                    .child(tr("composer.alt.question")),
            )
            .child(Textarea::new(&self.text).aria_label(tr("composer.alt.question")))
            .child(
                div()
                    .text_right()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(MAX_CHARACTERS.saturating_sub(used).to_string()),
            )
    }
}

pub(super) fn open_alt_text(
    composer: &WeakEntity<Composer>,
    image: u64,
    window: &mut Window,
    cx: &mut App,
) {
    let alt = composer.read_with(cx, |this, _| this.tray.alt(image).map(str::to_owned));
    let alt = alt.ok().flatten().unwrap_or_default();
    let form = cx.new(|cx| AltTextForm::new(alt, window, cx));
    let text = form.read(cx).text.clone();
    let composer = composer.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let (composer, saved) = (composer.clone(), form.clone());
        let footer = DialogFooter::new()
            .child(
                Button::new("alt-text-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("alt-text-save")
                    .debug_selector(|| "composer/alt-text-save".into())
                    .primary()
                    .label(tr("common.save"))
                    .on_click(move |_, window, cx| {
                        let alt = saved.read(cx).value(cx);
                        composer
                            .update(cx, |this, cx| {
                                this.tray.set_alt(image, Some(alt));
                                this.schedule_draft_save(cx);
                                cx.notify();
                            })
                            .ok();
                        window.close_dialog(cx);
                    }),
            );
        dialog
            .title(tr("composer.alt.title"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        text.update(cx, |text, cx| text.focus(window, cx));
    });
}

use std::collections::HashSet;
use std::rc::Rc;

use app_ui_kit::spoken::{SpokenControl as _, joined, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::reaction_picker::{Offer, ReactionPicker, emoji_name};
use super::reaction_pills::quick_reaction;
use super::widgets::{Corner, corner_badge, icon};
use crate::app_state::{AppEvent, AppState};
use crate::default_reactions::{
    filled, place_in_slot, quick_reaction_glyphs, reaction_id_for_glyph, slots_for,
};
use crate::emoji;
use crate::emoticons::{SKIN_TONE_COUNT, picture, with_tone};
use crate::i18n::tr;
use crate::theme;

const TONE_SAMPLE: &str = "\u{1F44D}";
const DIALOG_WIDTH: f32 = 440.;
const SLOT_SIZE: f32 = 48.;
const SLOT_GLYPH_SIZE: f32 = 26.;
const TONE_SIZE: f32 = 36.;
const TONE_GLYPH_SIZE: f32 = 20.;
const REMOVE_SIZE: f32 = 18.;
const REMOVE_OVERHANG: f32 = 5.;
const SECTION_GAP: f32 = 16.;
const TEXT_SIZE: f32 = 13.;

struct CustomizeForm {
    state: Entity<AppState>,
    picker: Entity<ReactionPicker>,
    saved_ids: Vec<String>,
    saved_tone: u8,
    slots: Vec<Option<String>>,
    skin_tone: u8,
    _images: Subscription,
}

impl CustomizeForm {
    fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (saved_ids, saved_tone, store) = {
            let app = state.read(cx);
            (
                app.default_reactions(),
                teams_core::skin_tone(&app.store),
                app.store.clone(),
            )
        };
        let recent = cx.new(|_| emoji::Recent::load(&store));
        let picker_state = state.clone();
        let picker =
            cx.new(|cx| ReactionPicker::new(picker_state, recent, window, cx).for_customizing());
        let images = cx.subscribe(&state, |form, state, event: &AppEvent, cx| match event {
            AppEvent::Images(_) => cx.notify(),
            // Opened on cached chats: nothing could be fetched before.
            AppEvent::EngineReady => {
                let reactions = filled(&form.slots);
                state.update(cx, |state, cx| {
                    state.request_custom_emoji_images(&reactions, cx)
                });
            }
            _ => {}
        });
        state.update(cx, |state, cx| {
            state.request_custom_emoji_images(&saved_ids, cx)
        });
        CustomizeForm {
            state,
            picker,
            slots: slots_for(&saved_ids),
            saved_ids,
            saved_tone,
            skin_tone: saved_tone,
            _images: images,
        }
    }

    fn unchanged(&self) -> bool {
        filled(&self.slots) == self.saved_ids && self.skin_tone == self.saved_tone
    }

    fn place(&mut self, index: usize, glyph: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reaction_id) = reaction_id_for_glyph(glyph) {
            self.state.update(cx, |state, cx| {
                state.request_custom_emoji_images(std::slice::from_ref(&reaction_id), cx)
            });
            place_in_slot(&mut self.slots, index, reaction_id);
            changed(window, cx);
        }
    }

    fn remove(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(slot) = self.slots.get_mut(index) {
            *slot = None;
            changed(window, cx);
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reaction_ids = filled(&self.slots);
        let (tone_changed, tone) = (self.skin_tone != self.saved_tone, self.skin_tone);
        self.state.update(cx, |state, cx| {
            if tone_changed {
                state.set_skin_tone(tone, cx);
            }
            state.set_default_reactions(reaction_ids, cx);
        });
        window.close_dialog(cx);
    }

    fn slot_glyph(&self, reaction_id: &str) -> Option<String> {
        quick_reaction_glyphs(&[reaction_id.to_owned()], self.skin_tone)
            .into_iter()
            .next()
    }

    fn slot(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let glyph = self
            .slots
            .get(index)
            .cloned()
            .flatten()
            .and_then(|reaction_id| self.slot_glyph(&reaction_id));
        let label = if glyph.is_some() {
            tr("reactions.remove")
        } else {
            tr("reactions.choose_emoji")
        };
        let chosen = glyph.as_deref().map(emoji_name).unwrap_or_default();
        let remove_label = joined([tr("reactions.remove"), chosen.clone()]);
        let trigger = Button::new(("customize-reaction-slot", index))
            .size(px(SLOT_SIZE))
            .rounded(px(10.))
            .tooltip(label)
            .accessibility_label(joined([tr("reactions.choose_emoji"), chosen]))
            .map(|button| match &glyph {
                Some(glyph) => button.child(
                    div()
                        .min_w_0()
                        .text_size(px(SLOT_GLYPH_SIZE))
                        .font_family(theme::EMOJI_FONT_FAMILY)
                        .child(quick_reaction(
                            glyph,
                            SLOT_GLYPH_SIZE,
                            &self.state.read(cx).directory,
                        )),
                ),
                None => button.child(icon(IconName::Plus, 18., theme::text_muted())),
            });
        let (picker, view) = (self.picker.clone(), cx.entity().downgrade());
        let selected: HashSet<String> = glyph.iter().cloned().collect();
        let popover = Popover::new(("customize-reaction-picker", index))
            .accessibility_label(tr("reactions.choose_emoji"))
            .anchor(Anchor::TopLeft)
            .trigger(trigger)
            .on_open_change({
                let picker = self.picker.clone();
                move |open, window, cx| {
                    if *open {
                        picker.update(cx, |picker, cx| picker.reset(window, cx));
                    }
                }
            })
            .content(move |_, _, cx| {
                let popover = cx.entity().downgrade();
                let view = view.clone();
                picker.update(cx, |picker, cx| {
                    picker.set_target(
                        Rc::new(move |glyph, window, cx| {
                            view.update(cx, |form, cx| form.place(index, glyph, window, cx))
                                .ok();
                        }),
                        Rc::new(|_, _| {}),
                        popover,
                        selected.clone(),
                        Offer::DefaultReactions,
                        cx,
                    )
                });
                picker.clone()
            });
        let remove = glyph.is_some().then(|| {
            corner_badge(Corner::TopRight, REMOVE_OVERHANG).child(
                div()
                    .id(("customize-reaction-remove", index))
                    .button_named(remove_label)
                    .size(px(REMOVE_SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(theme::popup_hover())
                    .hover(|button| button.bg(theme::row_hover()))
                    .child(icon(IconName::X, 10., theme::text_soft()))
                    .tooltip(|window, cx| Tooltip::new(tr("reactions.remove")).build(window, cx))
                    .on_click(cx.listener(move |form, _, window, cx| {
                        cx.stop_propagation();
                        form.remove(index, window, cx);
                    })),
            )
        });
        div()
            .relative()
            .child(popover)
            .children(remove)
            .into_any_element()
    }

    fn tone_choice(&self, tone: u8, cx: &mut Context<Self>) -> AnyElement {
        let selected = tone == self.skin_tone;
        let sample = with_tone(TONE_SAMPLE, tone);
        div()
            .id(("customize-skin-tone", usize::from(tone)))
            .button_named(sample.clone())
            .aria_toggled(selected.into())
            .size(px(TONE_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .text_size(px(TONE_GLYPH_SIZE))
            .font_family(theme::EMOJI_FONT_FAMILY)
            .when(selected, |choice| choice.bg(theme::reaction_on_own()))
            .when(!selected, |choice| {
                choice.hover(|choice| choice.bg(theme::popup_hover()))
            })
            .child(picture(&sample, TONE_GLYPH_SIZE))
            .on_click(cx.listener(move |form, _, window, cx| {
                form.skin_tone = tone;
                changed(window, cx);
            }))
            .into_any_element()
    }
}

impl Render for CustomizeForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let slots: Vec<AnyElement> = (0..self.slots.len())
            .map(|index| self.slot(index, cx))
            .collect();
        let tones: Vec<AnyElement> = (0..=SKIN_TONE_COUNT)
            .map(|tone| self.tone_choice(tone, cx))
            .collect();
        v_flex()
            .gap(px(SECTION_GAP))
            .text_size(px(TEXT_SIZE))
            .text_color(theme::text())
            .child(
                read_text("customize-text", tr("reactions.customize_description"))
                    .text_color(theme::text_soft()),
            )
            .child(
                h_flex()
                    .justify_center()
                    .gap(px(10.))
                    .py(px(4.))
                    .children(slots),
            )
            .child(
                read_text("skin-tone-text", tr("reactions.skin_tone_text"))
                    .text_color(theme::text_soft()),
            )
            .child(h_flex().gap(px(6.)).children(tones))
    }
}

/// The dialog footer is built by the window root, so Save only re-evaluates `unchanged` on a window refresh.
fn changed(window: &mut Window, cx: &mut Context<CustomizeForm>) {
    cx.notify();
    window.refresh();
}

pub fn open_customize_reactions(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| CustomizeForm::new(state, window, cx));
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit_form = form.clone();
        let unchanged = form.read(cx).unchanged();
        let footer = DialogFooter::new()
            .child(
                Button::new("customize-reactions-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("customize-reactions-save")
                    .primary()
                    .label(tr("common.save"))
                    .disabled(unchanged)
                    .on_click(move |_, window, cx| {
                        submit_form.update(cx, |form, cx| form.save(window, cx));
                    }),
            );
        dialog
            .title(tr("reactions.customize_title"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
}

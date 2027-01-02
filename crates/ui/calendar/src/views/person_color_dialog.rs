//! "Custom" in the colour menu of a person's calendar: any colour, by sliders or hex value.

use chatsvc::outlook_people_calendars::PersonCalendar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::color_picker::ColorPickerState;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::Input;
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::CalendarState;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 380.;
const PREVIEW: f32 = 36.;
const LABEL_WIDTH: f32 = 96.;

struct CustomColorForm {
    state: Entity<CalendarState>,
    person: String,
    picker: Entity<ColorPickerState>,
    _picked: Subscription,
}

/// RGB without the opacity, which a calendar colour does not have.
fn rgb_of(color: Hsla) -> u32 {
    let color = Rgba::from(color);
    let byte = |part: f32| (part.clamp(0., 1.) * 255.).round() as u32;
    byte(color.r) << 16 | byte(color.g) << 8 | byte(color.b)
}

impl CustomColorForm {
    fn submit(&mut self, cx: &mut Context<Self>) {
        // A hex value counts without Enter too.
        let Some(color) = self.picker.read(cx).displayed_color() else {
            return;
        };
        self.state.update(cx, |state, cx| {
            state.color_person_calendar(&self.person, Some(rgb_of(color)), cx)
        });
    }
}

impl Render for CustomColorForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let picker = self.picker.read(cx);
        let color = picker.displayed_color().unwrap_or_else(theme::accent);
        let row = |label: &str, slider: &Entity<SliderState>| {
            h_flex()
                .gap(px(12.))
                .items_center()
                .child(
                    div()
                        .w(px(LABEL_WIDTH))
                        .flex_none()
                        .text_size(theme::text_label())
                        .text_color(theme::text_soft())
                        .child(tr(label)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Slider::new(slider).accessibility_label(tr(label))),
                )
        };
        let sliders = picker.sliders();
        v_flex()
            .debug_selector(|| "person-color".into())
            .gap(px(14.))
            .child(
                h_flex()
                    .gap(px(12.))
                    .items_center()
                    .child(
                        div()
                            .size(px(PREVIEW))
                            .flex_none()
                            .rounded(px(8.))
                            .bg(color.opacity(1.)),
                    )
                    .child(div().flex_1().min_w_0().child(
                        Input::new(picker.hex_input()).aria_label(tr("calendar.view.color_hex")),
                    )),
            )
            .child(row("calendar.view.color_hue", sliders.hue()))
            .child(row("calendar.view.color_saturation", sliders.saturation()))
            .child(row("calendar.view.color_brightness", sliders.lightness()))
    }
}

/// Starts from the colour the person has now.
pub fn open_custom_color(
    state: Entity<CalendarState>,
    person: &PersonCalendar,
    color: u32,
    window: &mut Window,
    cx: &mut App,
) {
    let (person, name) = (person.id.clone(), person.name.clone());
    let form = cx.new(|cx| {
        let picker = cx.new(|cx| ColorPickerState::new(window, cx));
        picker.update(cx, |picker, cx| {
            picker.set_value(theme::color(color), window, cx)
        });
        let picked = cx.observe(&picker, |_, _, cx| cx.notify());
        CustomColorForm {
            state,
            person,
            picker,
            _picked: picked,
        }
    });
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let submit = form.clone();
        let enter = form.clone();
        let footer = DialogFooter::new()
            .child(
                Button::new("person-color-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("person-color-confirm")
                    .primary()
                    .label(tr("common.save"))
                    .on_click(move |_, window, cx| {
                        submit.update(cx, |form, cx| form.submit(cx));
                        window.close_dialog(cx);
                    }),
            );
        dialog
            .title(name.clone())
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .footer(footer)
            .on_ok(move |_, _, cx| {
                enter.update(cx, |form, cx| form.submit(cx));
                true
            })
    });
}

#[cfg(test)]
mod tests {
    use super::{rgb_of, theme};

    #[test]
    fn a_colour_survives_the_sliders_colour_space() {
        for color in [0x0000_78d4, 0x00fd_e300, 0x0012_3456, 0x00ff_ffff, 0] {
            assert_eq!(rgb_of(theme::color(color)), color);
        }
    }
}

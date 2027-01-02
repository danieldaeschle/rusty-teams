use std::ops::Range;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{Draft, FormatState, LineKind, MarkKind, SizeStep, TypingStyle};

use super::Composer;
use super::FormatButton;
use super::menu_keys::row_spoken;
use super::table::CellFormat;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};

const SWATCH: f32 = 24.;
const SWATCH_GAP: f32 = 6.;
pub(super) const SWATCH_COLUMNS: usize = 4;
const POPUP_PADDING: f32 = 8.;
const MENU_WIDTH: f32 = 180.;
const FONT_SIZE_MENU_WIDTH: f32 = 120.;
const MENU_PADDING: f32 = 4.;
const MENU_ROW_PADDING_X: f32 = 10.;
const MENU_ROW_PADDING_Y: f32 = 6.;
const STYLE_SIZES: [f32; 4] = [13., 20., 17., 15.];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FormatPopup {
    Highlight,
    FontColor,
    ParagraphStyle,
    FontSize,
}

pub(super) struct Swatch {
    pub(super) name: &'static str,
    pub(super) color: u32,
}

/// Teams' font colour palette (`categoryColors`, shades in the compose bundle).
pub(super) const FONT_COLORS: [Swatch; 8] = [
    Swatch {
        name: "composer.format.color_red",
        color: 0xB6424C,
    },
    Swatch {
        name: "composer.format.color_tuscan_orange",
        color: 0xCD5937,
    },
    Swatch {
        name: "composer.format.color_sunglow",
        color: 0xFDC030,
    },
    Swatch {
        name: "composer.format.color_pear",
        color: 0xBDCB4C,
    },
    Swatch {
        name: "composer.format.color_eucalyptus",
        color: 0x2B9B62,
    },
    Swatch {
        name: "composer.format.color_faded_jade",
        color: 0x37797B,
    },
    Swatch {
        name: "composer.format.color_fun_blue",
        color: 0x1E53A3,
    },
    Swatch {
        name: "composer.format.color_tyrian_purple",
        color: 0xA5397A,
    },
];

pub(super) const HIGHLIGHT_COLORS: [Swatch; 8] = [
    Swatch {
        name: "composer.format.color_kobi_red",
        color: 0xDF9299,
    },
    Swatch {
        name: "composer.format.color_rose_bud",
        color: 0xF4A593,
    },
    Swatch {
        name: "composer.format.color_goldenrod",
        color: 0xFDD472,
    },
    Swatch {
        name: "composer.format.color_primrose",
        color: 0xE5F18F,
    },
    Swatch {
        name: "composer.format.color_mantis",
        color: 0x82CDA8,
    },
    Swatch {
        name: "composer.format.color_regent_blue",
        color: 0x9DD9DB,
    },
    Swatch {
        name: "composer.format.color_periwinkle_grey",
        color: 0xC7D4E8,
    },
    Swatch {
        name: "composer.format.color_pale_rose",
        color: 0xEBD3E1,
    },
];

pub(super) const PARAGRAPH_STYLES: [(Option<u8>, &str); 4] = [
    (None, "composer.format.style_paragraph"),
    (Some(1), "composer.format.style_heading_1"),
    (Some(2), "composer.format.style_heading_2"),
    (Some(3), "composer.format.style_heading_3"),
];

/// Teams' Font size menu (`compose_font_size`): Large is `x-large`, Medium removes the size,
/// Small is `xx-small`.
pub(super) const FONT_SIZES: [(Option<SizeStep>, FormatButton, &str); 3] = [
    (
        Some(SizeStep::Large),
        FormatButton::SizeLarge,
        "composer.format.size_large",
    ),
    (
        None,
        FormatButton::SizeNormal,
        "composer.format.size_medium",
    ),
    (
        Some(SizeStep::Small),
        FormatButton::SizeSmall,
        "composer.format.size_small",
    ),
];

pub(super) fn paragraph_label(level: Option<u8>) -> String {
    crate::i18n::tr(
        PARAGRAPH_STYLES
            .iter()
            .find(|(style, _)| *style == level)
            .map_or(PARAGRAPH_STYLES[0].1, |(_, key)| key),
    )
}

impl FormatPopup {
    pub(super) fn palette(self) -> &'static [Swatch] {
        match self {
            FormatPopup::FontColor => &FONT_COLORS,
            _ => &HIGHLIGHT_COLORS,
        }
    }

    fn button(self) -> FormatButton {
        match self {
            FormatPopup::Highlight => FormatButton::Highlight,
            FormatPopup::FontColor => FormatButton::FontColor,
            FormatPopup::ParagraphStyle => FormatButton::ParagraphStyle,
            FormatPopup::FontSize => FormatButton::FontSize,
        }
    }

    fn row_label(self, row: usize) -> String {
        match self {
            FormatPopup::ParagraphStyle => tr(PARAGRAPH_STYLES[row].1),
            FormatPopup::FontSize => tr(FONT_SIZES[row].2),
            FormatPopup::Highlight | FormatPopup::FontColor => self
                .palette()
                .get(row)
                .map_or_else(|| self.clear_label(), |swatch| tr(swatch.name)),
        }
    }

    fn clear_label(self) -> String {
        tr(match self {
            FormatPopup::FontColor => "composer.format.automatic",
            _ => "composer.format.no_highlight",
        })
    }

    fn marker(self) -> MarkKind {
        match self {
            FormatPopup::FontColor => MarkKind::Color(0),
            _ => MarkKind::Highlight(0),
        }
    }
}

fn swallow_mouse_down<E: InteractiveElement>(element: E) -> E {
    element.on_mouse_down(MouseButton::Left, |_, window, cx| {
        window.prevent_default();
        cx.stop_propagation();
    })
}

impl Composer {
    /// Closes the innermost format menu. False when its toolbar is gone and took the menu along.
    pub(super) fn close_format_menu(&mut self, cx: &App) -> bool {
        let shown = self.format_bar_open() || self.post_layout() || self.toolbar_requested(cx);
        let closed =
            self.format_popup.take().is_some() || std::mem::take(&mut self.format_overflow);
        closed && shown
    }

    pub(super) fn toggle_format_popup(&mut self, popup: FormatPopup, cx: &mut Context<Self>) {
        self.table_picker = None;
        self.table_menu = None;
        let open = [self.format_popup, self.menus_at_press.format_popup].contains(&Some(popup));
        self.format_popup = (!open).then_some(popup);
        self.format_menu_row = None;
        if self.format_bar_open() {
            self.toolbar_dismissed = Some(self.selection(cx));
        }
        cx.notify();
    }

    pub(super) fn toggle_format_overflow(&mut self, cx: &mut Context<Self>) {
        self.table_picker = None;
        self.table_menu = None;
        self.format_popup = None;
        self.format_overflow = !(self.format_overflow || self.menus_at_press.format_overflow);
        cx.notify();
    }

    fn close_format_popups(&mut self) {
        self.format_popup = None;
        self.format_overflow = false;
    }

    pub(super) fn apply_font_size(
        &mut self,
        size: Option<SizeStep>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.close_format_popups();
        self.set_size(size, window, cx);
    }

    pub(super) fn render_overflow_surface(&self, menu: Div, cx: &mut Context<Self>) -> AnyElement {
        menu.id("format-overflow-menu")
            .rounded(px(10.))
            .flyout_surface()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                let nested_open = this.format_popup.is_some()
                    || this.table_picker.is_some()
                    || this.table_menu.is_some();
                if !nested_open {
                    this.format_overflow = false;
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    /// Text typed at a collapsed cursor takes the change, a selection gets it at once.
    fn change_style(
        &mut self,
        typing: impl FnOnce(&mut TypingStyle, &[MarkKind]),
        apply: impl FnOnce(&mut Draft, Range<usize>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cell_has_focus(window, cx) {
            self.format_cell(typing, apply, window, cx);
            return;
        }
        let selection = self.mention_format_range(self.selection(cx), cx);
        if selection.is_empty() {
            let cursor = selection.start;
            let mut pending = self
                .pending_style
                .take()
                .filter(|pending| pending.at == cursor)
                .unwrap_or(TypingStyle {
                    at: cursor,
                    ..TypingStyle::default()
                });
            typing(&mut pending, &self.draft.style_at(cursor));
            self.pending_style = (!pending.is_empty()).then_some(pending);
        } else {
            apply(&mut self.draft, selection);
            self.commit(None, window, cx);
        }
        cx.notify();
    }

    pub(super) fn apply_color(
        &mut self,
        popup: FormatPopup,
        color: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_format_popups();
        match popup {
            FormatPopup::FontColor => self.change_style(
                |pending, active| pending.set_color(color, active),
                |draft, range| draft.set_color(range, color),
                window,
                cx,
            ),
            _ => self.change_style(
                |pending, active| pending.set_highlight(color, active),
                |draft, range| draft.set_highlight(range, color),
                window,
                cx,
            ),
        }
    }

    pub(super) fn clear_formatting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Emoji get their picture back when their code format is cleared.
        cx.defer_in(window, |this, window, cx| {
            this.sync_emoji_pictures(window, cx)
        });
        let selection = self.selection(cx);
        if selection.is_empty() && !self.cell_has_focus(window, cx) {
            self.draft.clear_formatting(selection.clone());
            self.commit(None, window, cx);
        }
        self.change_style(
            |pending, active| pending.clear(active),
            |draft, range| draft.clear_formatting(range),
            window,
            cx,
        );
    }

    pub(super) fn set_paragraph_style(
        &mut self,
        level: Option<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_format_popups();
        if self.cell_has_focus(window, cx) {
            return;
        }
        let selection = self.selection(cx);
        self.draft.set_heading(selection, level);
        self.commit(None, window, cx);
        cx.notify();
    }

    pub(super) fn indent_blocks(
        &mut self,
        outdent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.selection(cx);
        self.draft.indent_blocks(selection, outdent);
        self.commit(None, window, cx);
        cx.notify();
    }

    pub(super) fn insert_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cell_has_focus(window, cx) {
            return;
        }
        let cursor = self.draft.insert_rule(self.selection(cx).end);
        self.commit(Some(cursor), window, cx);
        cx.notify();
    }

    pub(super) fn toggle_code_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cell_has_focus(window, cx) {
            return;
        }
        let selection = self.selection(cx);
        let first_line = self.draft.line_at(selection.start);
        let last_line = self
            .draft
            .line_at(selection.end.saturating_sub(1).max(selection.start));
        if self
            .person_mention_ranges(cx)
            .any(|mention| (first_line..=last_line).contains(&self.draft.line_at(mention.start)))
        {
            return;
        }
        self.toggle_lines(LineKind::Code(None), window, cx);
    }

    pub(super) fn current_color(
        &self,
        popup: FormatPopup,
        cell: Option<&CellFormat>,
        cx: &App,
    ) -> Option<u32> {
        let (draft, pending, selection) = match cell {
            Some(cell) => (&cell.draft, cell.pending.as_ref(), cell.selection.clone()),
            None => (&self.draft, self.pending_style.as_ref(), self.selection(cx)),
        };
        let marker = popup.marker();
        if !selection.is_empty() {
            return draft.color_in(selection, &marker);
        }
        let style = draft.style_at(selection.start);
        let style = match pending {
            Some(pending) if pending.at == selection.start => pending.apply(style),
            _ => style,
        };
        style.into_iter().find_map(|kind| match kind {
            MarkKind::Color(color) if marker.same_format(&kind) => Some(color),
            MarkKind::Highlight(color) if marker.same_format(&kind) => Some(color),
            _ => None,
        })
    }

    pub(super) fn render_format_popup(
        &self,
        popup: FormatPopup,
        cell: Option<&CellFormat>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.format_popup != Some(popup) {
            return None;
        }
        let row = self.format_menu_row(popup, cell, cx);
        let content = match popup {
            FormatPopup::ParagraphStyle => self.render_paragraph_menu(row, cx),
            FormatPopup::FontSize => self.render_font_size_menu(row, cell, cx),
            _ => self.render_color_picker(popup, row, cell, cx),
        };
        let role = match popup {
            FormatPopup::ParagraphStyle | FormatPopup::FontSize => Role::Menu,
            FormatPopup::Highlight | FormatPopup::FontColor => Role::Group,
        };
        Some(
            content
                .id(ElementId::Name(format!("format-popup-{popup:?}").into()))
                .role(role)
                .aria_label(popup.button().menu_label())
                .child(row_spoken(row, popup.row_label(row)))
                .rounded(px(10.))
                .flyout_surface()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.format_popup = None;
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    fn render_color_picker(
        &self,
        popup: FormatPopup,
        highlighted: usize,
        cell: Option<&CellFormat>,
        cx: &mut Context<Self>,
    ) -> Div {
        let current = self.current_color(popup, cell, cx);
        let rows = popup.palette().chunks(SWATCH_COLUMNS).map(|row| {
            h_flex()
                .gap(px(SWATCH_GAP))
                .children(row.iter().map(|swatch| {
                    let color = swatch.color;
                    let name = swatch.name;
                    let selected = current == Some(color);
                    let has_keys = self.format_menu_row.is_some()
                        && popup.palette().get(highlighted).map(|swatch| swatch.color)
                            == Some(color);
                    swallow_mouse_down(
                        div()
                            .id(ElementId::Name(
                                format!("swatch-{popup:?}-{color:06x}").into(),
                            ))
                            .button_named(tr(name))
                            .aria_toggled(selected.into())
                            .size(px(SWATCH))
                            .rounded(px(SWATCH / 2.))
                            .bg(rgb(color))
                            .cursor_pointer()
                            .border_2()
                            .border_color(if has_keys {
                                theme::accent()
                            } else if selected {
                                theme::text()
                            } else {
                                transparent_black()
                            })
                            .hover(|swatch| swatch.opacity(0.85))
                            .tooltip(move |window, cx| Tooltip::new(tr(name)).build(window, cx)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_color(popup, Some(color), window, cx)
                    }))
                }))
        });
        let clear = swallow_mouse_down(
            div()
                .id(ElementId::Name(format!("swatch-{popup:?}-clear").into()))
                .button_named(popup.clear_label())
                .w_full()
                .py(px(MENU_ROW_PADDING_Y))
                .rounded(px(6.))
                .flex()
                .justify_center()
                .text_size(theme::text_small())
                .text_color(theme::text())
                .cursor_pointer()
                .when(highlighted == popup.palette().len(), |row| {
                    row.bg(theme::popup_hover())
                })
                .hover(|row| row.bg(theme::popup_hover())),
        )
        .on_click(cx.listener(move |this, _, window, cx| this.apply_color(popup, None, window, cx)))
        .child(popup.clear_label());
        v_flex()
            .p(px(POPUP_PADDING))
            .gap(px(SWATCH_GAP))
            .children(rows)
            .child(clear)
    }

    pub(super) fn size_state(
        &self,
        size: FormatButton,
        cell: Option<&CellFormat>,
        cx: &App,
    ) -> FormatState {
        match cell {
            Some(cell) => {
                self.format_state_in(&cell.draft, cell.pending.as_ref(), size, &cell.selection)
            }
            None => self.format_state(size, &self.selection(cx)),
        }
    }

    fn render_font_size_menu(
        &self,
        highlighted: usize,
        cell: Option<&CellFormat>,
        cx: &mut Context<Self>,
    ) -> Div {
        let rows = (FONT_SIZES.iter().enumerate()).map(|(index, (size, button, label))| {
            let size = *size;
            let chosen = self.size_state(*button, cell, cx) == FormatState::On;
            let current = size.is_some() && chosen;
            swallow_mouse_down(
                div()
                    .id(ElementId::Name(format!("font-size-{label}").into()))
                    .role(Role::MenuItemRadio)
                    .aria_label(tr(label))
                    .aria_toggled(chosen.into())
                    .px(px(MENU_ROW_PADDING_X))
                    .py(px(MENU_ROW_PADDING_Y))
                    .rounded(px(6.))
                    .text_size(theme::text_label())
                    .text_color(theme::text())
                    .when(current, |row| row.font_weight(FontWeight::BOLD))
                    .when(index == highlighted, |row| row.bg(theme::popup_hover()))
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::popup_hover())),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.apply_font_size(size, window, cx)),
            )
            .child(tr(label))
        });
        v_flex()
            .min_w(px(FONT_SIZE_MENU_WIDTH))
            .p(px(MENU_PADDING))
            .children(rows)
    }

    fn render_paragraph_menu(&self, highlighted: usize, cx: &mut Context<Self>) -> Div {
        let current = self.draft.heading_at(self.selection(cx).start);
        let rows = PARAGRAPH_STYLES.iter().zip(STYLE_SIZES).enumerate().map(
            |(index, ((level, label), size))| {
                let level = *level;
                swallow_mouse_down(
                    div()
                        .id(ElementId::Name(format!("paragraph-style-{level:?}").into()))
                        .role(Role::MenuItemRadio)
                        .aria_label(tr(label))
                        .aria_toggled((level == current).into())
                        .px(px(MENU_ROW_PADDING_X))
                        .py(px(MENU_ROW_PADDING_Y))
                        .rounded(px(6.))
                        .text_size(px(size))
                        .text_color(theme::text())
                        .when(level.is_some(), |row| row.font_weight(FontWeight::BOLD))
                        .cursor_pointer()
                        .when(index == highlighted, |row| row.bg(theme::popup_hover()))
                        .hover(|row| row.bg(theme::popup_hover())),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_paragraph_style(level, window, cx)
                }))
                .child(crate::i18n::tr(label))
            },
        );
        v_flex()
            .min_w(px(MENU_WIDTH))
            .p(px(MENU_PADDING))
            .children(rows)
    }
}

#[cfg(test)]
mod tests {
    use teams_core::SizeStep;

    use super::{FONT_COLORS, FONT_SIZES, HIGHLIGHT_COLORS, PARAGRAPH_STYLES, paragraph_label};

    /// Paste snaps colours to these palettes in `teams-core`; the swatches must offer the same.
    #[test]
    fn swatches_are_the_paste_palettes() {
        assert_eq!(
            FONT_COLORS.map(|swatch| swatch.color),
            teams_core::FONT_COLORS
        );
        assert_eq!(
            HIGHLIGHT_COLORS.map(|swatch| swatch.color),
            teams_core::HIGHLIGHT_COLORS
        );
    }

    #[test]
    fn font_sizes_read_like_teams() {
        let _guard = crate::i18n::locale_test_lock();
        assert_eq!(
            FONT_SIZES.map(|(_, _, label)| crate::i18n::tr(label)),
            ["Large", "Medium", "Small"]
        );
        assert_eq!(
            FONT_SIZES.map(|(size, _, _)| size),
            [Some(SizeStep::Large), None, Some(SizeStep::Small)]
        );
    }

    #[test]
    fn palettes_hold_the_eight_teams_colours_each() {
        let _guard = crate::i18n::locale_test_lock();
        assert_eq!(FONT_COLORS.len(), 8);
        assert_eq!(HIGHLIGHT_COLORS.len(), 8);
        assert_eq!(FONT_COLORS[0].color, 0xB6424C);
        assert_eq!(crate::i18n::tr(HIGHLIGHT_COLORS[2].name), "Goldenrod");
    }

    #[test]
    fn paragraph_styles_read_like_teams() {
        let _guard = crate::i18n::locale_test_lock();
        assert_eq!(
            PARAGRAPH_STYLES.map(|(_, key)| crate::i18n::tr(key)),
            ["Paragraph", "Heading 1", "Heading 2", "Heading 3"]
        );
        assert_eq!(paragraph_label(Some(2)), "Heading 2");
        assert_eq!(paragraph_label(None), "Paragraph");
    }

    #[gpui_kit::test]
    fn the_color_and_size_menus_show_the_focused_cell_format(cx: &mut gpui_kit::TestAppContext) {
        use std::sync::Arc;

        use gpui_kit::{AppContext as _, WindowOptions};
        use store::Store;
        use teams_core::{FormatState, SizeStep};

        use super::super::{Composer, FormatButton};
        use super::FormatPopup;
        use crate::app_state::{AppState, Mode};

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (handle, composer) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Composer::new(app, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| composer.insert_table(1, 2, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let cell = composer
                    .focused_cell_input(window, cx)
                    .expect("cell focused");
                cell.update(cx, |state, cx| {
                    state.replace("red", window, cx);
                    state.set_selected_range(0..3, cx);
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.apply_color(FormatPopup::FontColor, Some(0xB6424C), window, cx);
                composer.apply_color(FormatPopup::Highlight, Some(0xFFF100), window, cx);
                composer.apply_font_size(Some(SizeStep::Large), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let (color, highlight, large) = cx
            .update_window(handle, |_, window, cx| {
                let c = composer.read(cx);
                let cell = c.cell_format(window, cx).expect("cell still focused");
                (
                    c.current_color(FormatPopup::FontColor, Some(&cell), cx),
                    c.current_color(FormatPopup::Highlight, Some(&cell), cx),
                    c.format_state_in(
                        &cell.draft,
                        cell.pending.as_ref(),
                        FormatButton::SizeLarge,
                        &cell.selection,
                    ),
                )
            })
            .unwrap();
        assert_eq!(color, Some(0xB6424C));
        assert_eq!(highlight, Some(0xFFF100));
        assert_eq!(large, FormatState::On);
    }
}

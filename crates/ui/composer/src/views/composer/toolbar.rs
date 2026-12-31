use super::*;

use super::COMPOSER_BUTTON_INSET;
use super::COMPOSER_BUTTON_SIZE;
use super::COMPOSER_FORMAT_BAR_TAG;
use super::COMPOSER_FORMAT_DIVIDER_TAG;
use super::LinkEditor;
use super::StepKind;

use super::super::actions::OpenSwitcher;
use super::super::format_toolbar::{self, ButtonState, FormatButton};
use super::format_menus::{FormatPopup, paragraph_label};
use super::table::{CellFormat, TableLineMenu};
use crate::i18n::tr;
use crate::theme::{self};
use gpui_kit::component::{
    h_flex,
    input::{InputEvent, InputState},
    native_menu::NativeMenu,
    v_flex,
};
use serde::Deserialize;
use std::ops::Range;
use std::rc::Rc;
use teams_core::{
    CUSTOM_EMOJI_MARK, Draft, FormatState, LineKind, MarkKind, OBJECT_MARK, RULE_MARK, SizeStep,
    TABLE_MARK, TypingStyle, changed_span, link_url, map_offset,
};

/// Line breaks and the characters that stand for pictures, tables and rules in a draft.
const NOT_IN_LINK_TEXT: [char; 5] = ['\n', OBJECT_MARK, TABLE_MARK, CUSTOM_EMOJI_MARK, RULE_MARK];

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = composer, no_json)]
pub struct OpenDraftLink {
    pub url: String,
}

actions!(composer, [EditDraftLink, RemoveDraftLink]);

impl Composer {
    pub(super) fn toggle_mark(&mut self, kind: MarkKind, window: &Window, cx: &mut Context<Self>) {
        if matches!(kind, MarkKind::Code) {
            // Emoji lose their picture in code and get it back outside.
            cx.defer_in(window, |this, window, cx| {
                this.sync_emoji_pictures(window, cx)
            });
        }
        let (typing_kind, cell_kind) = (kind.clone(), kind.clone());
        if self.format_cell(
            |pending, active| pending.toggle(typing_kind, active),
            |draft, range| draft.toggle(range, cell_kind),
            window,
            cx,
        ) {
            return;
        }
        let selection = self.mention_format_range(self.selection(cx), cx);
        if matches!(kind, MarkKind::Code) && self.mention_touches(&selection, cx) {
            return;
        }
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
            pending.toggle(kind, &self.draft.style_at(cursor));
            self.pending_style = (!pending.is_empty()).then_some(pending);
        } else {
            self.draft.toggle(selection, kind);
            self.draft.take_edits();
            self.record(StepKind::Other, cx);
            self.refresh_style(cx);
            self.schedule_draft_save(cx);
        }
        cx.notify();
    }
    pub(super) fn set_size(
        &mut self,
        size: Option<SizeStep>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.format_cell(
            |pending, active| pending.set_size(size, active),
            |draft, range| draft.set_size(range, size),
            window,
            cx,
        ) {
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
            pending.set_size(size, &self.draft.style_at(cursor));
            self.pending_style = (!pending.is_empty()).then_some(pending);
        } else {
            self.draft.set_size(selection, size);
            self.draft.take_edits();
            self.record(StepKind::Other, cx);
            self.refresh_style(cx);
            self.schedule_draft_save(cx);
        }
        cx.notify();
    }
    pub(super) fn normal_size_state(draft: &Draft, range: Range<usize>) -> FormatState {
        let sized = [SizeStep::Small, SizeStep::Large]
            .into_iter()
            .any(|step| draft.state(range.clone(), &MarkKind::Size(step)) != FormatState::Off);
        if sized {
            FormatState::Off
        } else {
            FormatState::On
        }
    }
    pub(super) fn toggle_lines(
        &mut self,
        kind: LineKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.selection(cx);
        self.draft.toggle_lines(selection, kind);
        self.commit(None, window, cx);
        cx.notify();
    }
    pub(super) fn press_format(
        &mut self,
        button: FormatButton,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !button.opens_popup() {
            self.format_overflow = false;
        }
        match button {
            FormatButton::Bold => self.toggle_mark(MarkKind::Bold, window, cx),
            FormatButton::Italic => self.toggle_mark(MarkKind::Italic, window, cx),
            FormatButton::Underline => self.toggle_mark(MarkKind::Underline, window, cx),
            FormatButton::Strike => self.toggle_mark(MarkKind::Strike, window, cx),
            FormatButton::Superscript => self.toggle_mark(MarkKind::Superscript, window, cx),
            FormatButton::Subscript => self.toggle_mark(MarkKind::Subscript, window, cx),
            FormatButton::SizeSmall => self.set_size(Some(SizeStep::Small), window, cx),
            FormatButton::SizeNormal => self.set_size(None, window, cx),
            FormatButton::SizeLarge => self.set_size(Some(SizeStep::Large), window, cx),
            FormatButton::Code => self.toggle_mark(MarkKind::Code, window, cx),
            FormatButton::Link if self.link_editor.is_some() => self.close_link_editor(window, cx),
            FormatButton::Link => self.open_link_editor(window, cx),
            FormatButton::Bulleted => self.toggle_lines(LineKind::Bullet(0), window, cx),
            FormatButton::Numbered => self.toggle_lines(LineKind::Numbered(0), window, cx),
            FormatButton::Quote => self.toggle_lines(LineKind::Quote, window, cx),
            FormatButton::Table => {
                self.table_menu = None;
                self.toolbar_dismissed = Some(self.selection(cx));
                self.table_picker = None;
                if !self.menus_at_press.table_picker {
                    self.open_table_picker(cx);
                }
            }
            FormatButton::TableInsertLine => {
                self.press_table_menu(TableLineMenu::Insert, window, cx);
            }
            FormatButton::TableRemoveLine => {
                self.press_table_menu(TableLineMenu::Remove, window, cx);
            }
            FormatButton::Highlight => self.toggle_format_popup(FormatPopup::Highlight, cx),
            FormatButton::FontColor => self.toggle_format_popup(FormatPopup::FontColor, cx),
            FormatButton::ParagraphStyle => {
                self.toggle_format_popup(FormatPopup::ParagraphStyle, cx)
            }
            FormatButton::ClearFormatting => self.clear_formatting(window, cx),
            FormatButton::Outdent => self.indent_blocks(true, window, cx),
            FormatButton::Indent => self.indent_blocks(false, window, cx),
            FormatButton::CodeBlock => self.toggle_code_block(window, cx),
            FormatButton::Rule => self.insert_rule(window, cx),
            FormatButton::FontSize => self.toggle_format_popup(FormatPopup::FontSize, cx),
            FormatButton::More => self.toggle_format_overflow(cx),
        }
    }
    fn typing_state(
        draft: &Draft,
        pending: Option<&TypingStyle>,
        cursor: usize,
        kind: &MarkKind,
    ) -> FormatState {
        let style = draft.style_at(cursor);
        let style = match pending {
            Some(pending) if pending.at == cursor => pending.apply(style),
            _ => style,
        };
        if style.iter().any(|active| active.same_format(kind)) {
            FormatState::On
        } else {
            FormatState::Off
        }
    }
    pub(super) fn format_state(
        &self,
        button: FormatButton,
        selection: &Range<usize>,
    ) -> FormatState {
        self.format_state_in(&self.draft, self.pending_style.as_ref(), button, selection)
    }

    pub(super) fn format_state_in(
        &self,
        draft: &Draft,
        pending: Option<&TypingStyle>,
        button: FormatButton,
        selection: &Range<usize>,
    ) -> FormatState {
        let range = selection.clone();
        let mark = match button {
            FormatButton::Bold => Some(MarkKind::Bold),
            FormatButton::Italic => Some(MarkKind::Italic),
            FormatButton::Underline => Some(MarkKind::Underline),
            FormatButton::Strike => Some(MarkKind::Strike),
            FormatButton::Superscript => Some(MarkKind::Superscript),
            FormatButton::Subscript => Some(MarkKind::Subscript),
            FormatButton::SizeSmall => Some(MarkKind::Size(SizeStep::Small)),
            FormatButton::SizeLarge => Some(MarkKind::Size(SizeStep::Large)),
            FormatButton::Code => Some(MarkKind::Code),
            FormatButton::Link => Some(MarkKind::Link(String::new())),
            _ => None,
        };
        if range.is_empty() {
            if let Some(kind) = &mark {
                return Self::typing_state(draft, pending, range.start, kind);
            }
            if button == FormatButton::SizeNormal {
                let sized = [SizeStep::Small, SizeStep::Large].into_iter().any(|step| {
                    Self::typing_state(draft, pending, range.start, &MarkKind::Size(step))
                        == FormatState::On
                });
                return if sized {
                    FormatState::Off
                } else {
                    FormatState::On
                };
            }
        }
        match button {
            FormatButton::Bold => draft.state(range, &MarkKind::Bold),
            FormatButton::Italic => draft.state(range, &MarkKind::Italic),
            FormatButton::Underline => draft.state(range, &MarkKind::Underline),
            FormatButton::Strike => draft.state(range, &MarkKind::Strike),
            FormatButton::Superscript => draft.state(range, &MarkKind::Superscript),
            FormatButton::Subscript => draft.state(range, &MarkKind::Subscript),
            FormatButton::SizeSmall => draft.state(range, &MarkKind::Size(SizeStep::Small)),
            FormatButton::SizeLarge => draft.state(range, &MarkKind::Size(SizeStep::Large)),
            FormatButton::SizeNormal => Self::normal_size_state(draft, range),
            FormatButton::Code => draft.state(range, &MarkKind::Code),
            FormatButton::Link => draft.state(range, &MarkKind::Link(String::new())),
            FormatButton::Bulleted => draft.line_state(range, &LineKind::Bullet(0)),
            FormatButton::Numbered => draft.line_state(range, &LineKind::Numbered(0)),
            FormatButton::Quote => draft.line_state(range, &LineKind::Quote),
            FormatButton::Table if self.table_picker.is_some() => FormatState::On,
            FormatButton::TableInsertLine
                if self
                    .table_menu
                    .is_some_and(|menu| menu.kind == TableLineMenu::Insert) =>
            {
                FormatState::On
            }
            FormatButton::TableRemoveLine
                if self
                    .table_menu
                    .is_some_and(|menu| menu.kind == TableLineMenu::Remove) =>
            {
                FormatState::On
            }
            FormatButton::Table | FormatButton::TableInsertLine | FormatButton::TableRemoveLine => {
                FormatState::Off
            }
            FormatButton::Highlight if self.format_popup == Some(FormatPopup::Highlight) => {
                FormatState::On
            }
            FormatButton::FontColor if self.format_popup == Some(FormatPopup::FontColor) => {
                FormatState::On
            }
            FormatButton::ParagraphStyle
                if self.format_popup == Some(FormatPopup::ParagraphStyle) =>
            {
                FormatState::On
            }
            FormatButton::FontSize if self.format_popup == Some(FormatPopup::FontSize) => {
                FormatState::On
            }
            FormatButton::More if self.format_overflow => FormatState::On,
            FormatButton::CodeBlock => draft.line_state(range, &LineKind::Code(None)),
            FormatButton::Highlight
            | FormatButton::FontColor
            | FormatButton::FontSize
            | FormatButton::More
            | FormatButton::ParagraphStyle
            | FormatButton::ClearFormatting
            | FormatButton::Outdent
            | FormatButton::Indent
            | FormatButton::Rule => FormatState::Off,
        }
    }
    pub(super) fn button_state(
        &self,
        button: FormatButton,
        selection: &Range<usize>,
        cell: Option<&CellFormat>,
    ) -> ButtonState {
        let in_table = cell.is_some();
        let enabled = match button {
            FormatButton::TableInsertLine | FormatButton::TableRemoveLine => in_table,
            FormatButton::Table | FormatButton::More => true,
            FormatButton::Outdent => !in_table && self.draft.can_outdent(selection.clone()),
            _ => !in_table || formats_cell_text(button),
        };
        let state = if enabled {
            ButtonState::enabled(match cell {
                Some(cell) => self.format_state_in(
                    &cell.draft,
                    cell.pending.as_ref(),
                    button,
                    &cell.selection,
                ),
                None => self.format_state(button, selection),
            })
        } else {
            ButtonState::disabled()
        };
        match button {
            FormatButton::ParagraphStyle => {
                state.with_label(paragraph_label(self.draft.heading_at(selection.start)))
            }
            _ => state,
        }
    }
    pub(super) fn format_bar_open(&self) -> bool {
        self.format_bar
            .contains(self.conversation_id.as_deref().unwrap_or_default())
    }
    pub(super) fn set_format_bar(&mut self, open: bool, cx: &mut Context<Self>) {
        let key = self.conversation_id.clone().unwrap_or_default();
        if open {
            self.format_bar.insert(key);
        } else {
            self.format_bar.remove(&key);
            self.table_picker = None;
            self.table_menu = None;
            self.format_popup = None;
            self.format_overflow = false;
        }
        cx.notify();
    }
    pub(super) fn toggle_format_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = !self.format_bar_open();
        self.set_format_bar(open, cx);
        if !self.cell_has_focus(window, cx) {
            self.focus(window, cx);
        }
    }
    pub(super) fn edit_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.link_editor.is_some() {
            return;
        }
        if self.draft.is_blank() && self.selection(cx).is_empty() {
            window.dispatch_action(Box::new(OpenSwitcher), cx);
            return;
        }
        self.open_link_editor(window, cx);
    }
    pub(super) fn open_link_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // IME text can sit in the field before the draft has it, and the selection counts it.
        self.on_change(window, cx);
        let selection = self.selection(cx);
        let range = self.link_range(&selection);
        if self.mention_touches(&range, cx) {
            return;
        }
        let prefill = self
            .draft
            .link_in(range.clone())
            .or_else(|| {
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .map(|text| text.trim().to_owned())
                    .filter(|text| super::render::looks_like_url(text))
            })
            .unwrap_or_default();
        let shown = &self.draft.text()[range.clone()];
        let text = (!shown.contains(NOT_IN_LINK_TEXT)).then(|| {
            let shown = shown.to_owned();
            cx.new(|cx| InputState::new(window, cx).default_value(shown))
        });
        let field = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("composer.toolbar.link_placeholder"))
                .default_value(prefill)
        });
        field.update(cx, |state, cx| {
            state.focus(window, cx);
            state.select_all(window, cx);
        });
        let edits = cx.subscribe(&field, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(editor) = this.link_editor.as_mut()
            {
                editor.refused = false;
                cx.notify();
            }
        });
        self.link_editor = Some(LinkEditor {
            range,
            draft_text: self.draft.text().to_owned(),
            selection,
            text,
            field,
            refused: false,
            _edits: edits,
        });
        cx.notify();
    }
    /// The whole link around the selection, or the selection without the marker of its list item.
    fn link_range(&self, selection: &Range<usize>) -> Range<usize> {
        if let Some((range, _)) = self.draft.link_around(selection) {
            return range;
        }
        let content = self
            .draft
            .content_range(self.draft.line_at(selection.start));
        let start = selection.start.max(content.start);
        start..selection.end.max(start)
    }
    /// Tab and Shift+Tab between the two fields. Returns whether the focus moved.
    pub(super) fn step_link_field(
        &self,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(LinkEditor {
            text: Some(text),
            field,
            ..
        }) = &self.link_editor
        else {
            return false;
        };
        let (from, to) = if back { (field, text) } else { (text, field) };
        if !from.focus_handle(cx).is_focused(window) {
            return false;
        }
        to.update(cx, |state, cx| {
            state.focus(window, cx);
            state.select_all(window, cx);
        });
        true
    }
    pub(super) fn apply_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut editor) = self.link_editor.take() else {
            return;
        };
        let shown = editor.draft_text[editor.range.clone()].to_owned();
        if !self.follow_draft(&mut editor) {
            self.focus(window, cx);
            cx.notify();
            return;
        }
        let typed = editor.field.read(cx).value().trim().to_owned();
        let text = editor.text.as_ref().map(|text| {
            let text = text.read(cx).value();
            text.replace(NOT_IN_LINK_TEXT, "")
        });
        let text = text.filter(|text| !text.trim().is_empty());
        // A new text for what is no link yet needs an address.
        let needs_address = self.draft.link_in(editor.range.clone()).is_none()
            && text.as_deref().is_some_and(|text| text != shown);
        let url = match link_url(&typed) {
            Some(url) => url,
            None if typed.is_empty() && !needs_address => String::new(),
            None => {
                self.link_editor = Some(LinkEditor {
                    refused: true,
                    ..editor
                });
                cx.notify();
                return;
            }
        };
        self.focus(window, cx);
        // A text field left empty shows the address, as for a link without a text.
        let text = match (&editor.text, text) {
            (Some(_), None) if !url.is_empty() => Some(url.clone()),
            (_, text) => text,
        };
        if editor.range.is_empty() {
            if !url.is_empty() {
                let text = text.as_deref().unwrap_or(&url);
                let end = self.draft.insert_link(editor.range.start, text, &url);
                self.commit(Some(end), window, cx);
            }
        } else if let Some(text) = text.filter(|text| *text != shown) {
            let end = self.draft.replace_link(editor.range, &text, &url);
            self.commit(Some(end), window, cx);
        } else {
            self.relink(editor.range, &url, editor.selection, window, cx);
        }
        cx.notify();
    }
    /// Moves the ranges of `editor` along with what changed in the draft since it opened. Returns
    /// false when the text to be replaced is no longer there.
    fn follow_draft(&self, editor: &mut LinkEditor) -> bool {
        let text = self.draft.text();
        if editor.draft_text == text {
            return true;
        }
        let (start, old_end, new_end) = changed_span(&editor.draft_text, text);
        let edits = [(start..old_end, text[start..new_end].to_owned())];
        let follow = |range: &Range<usize>| {
            if !range.is_empty() && range.end <= start {
                range.clone()
            } else {
                map_offset(&edits, range.start)..map_offset(&edits, range.end)
            }
        };
        let range = follow(&editor.range);
        if editor.text.is_some() && text[range.clone()] != editor.draft_text[editor.range.clone()] {
            return false;
        }
        editor.selection = follow(&editor.selection);
        editor.range = range;
        editor.draft_text = text.to_owned();
        true
    }
    /// A web address pasted over a selected text becomes its link. A selected address is replaced:
    /// it would show another address than it opens.
    pub(super) fn paste_link(
        &mut self,
        pasted: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pasted = pasted.trim();
        let selection = self.selection(cx);
        if selection.is_empty()
            || self.in_table(window, cx)
            || !super::render::looks_like_url(pasted)
        {
            return false;
        }
        let Some(url) = link_url(pasted) else {
            return false;
        };
        let range = self.link_range(&selection);
        let shown = self.draft.text()[range.clone()].trim();
        let only_objects = shown
            .chars()
            .all(|character| character.is_whitespace() || NOT_IN_LINK_TEXT.contains(&character));
        if only_objects || super::render::looks_like_url(shown) || self.mention_touches(&range, cx)
        {
            return false;
        }
        self.relink(range, &url, selection, window, cx);
        true
    }
    /// Links `range` to `url` or takes its link away, the text stays.
    fn relink(
        &mut self,
        range: Range<usize>,
        url: &str,
        selection: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.set_link(range, url);
        self.input.update(cx, |state, cx| {
            state.set_selected_range(selection.clone(), cx)
        });
        self.commit(None, window, cx);
        self.toolbar_dismissed = Some(selection);
    }
    /// Open, edit and remove for the link the context menu opened on.
    pub(super) fn link_menu(
        &self,
        menu: NativeMenu,
        target: &Range<usize>,
        editable: bool,
    ) -> NativeMenu {
        let Some((_, url)) = self.draft.link_around(target) else {
            return menu;
        };
        let url = url.to_owned();
        menu.menu(tr("common.open_link"), Box::new(OpenDraftLink { url }))
            .menu_with_disabled(
                tr("composer.menu.edit_link"),
                !editable,
                Box::new(EditDraftLink),
            )
            .menu(tr("composer.menu.remove_link"), Box::new(RemoveDraftLink))
            .separator()
    }
    pub(super) fn remove_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.selection(cx);
        if let Some((range, _)) = self.draft.link_around(&selection) {
            self.relink(range, "", selection, window, cx);
            cx.notify();
        }
    }
    pub(super) fn close_link_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut editor) = self.link_editor.take() else {
            return;
        };
        self.focus(window, cx);
        if self.follow_draft(&mut editor) {
            self.input.update(cx, |state, cx| {
                state.set_selected_range(editor.selection, cx)
            });
        }
        cx.notify();
    }
    pub(super) fn toolbar_requested(&self, cx: &App) -> bool {
        let selection = self.selection(cx);
        !selection.is_empty()
            && !self.mouse_selecting
            && self.toolbar_dismissed.as_ref() != Some(&selection)
            && !self.popup_is_open()
    }
    pub(super) fn render_toolbar(
        &self,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let composer = cx.entity().downgrade();
        let floating = focused
            && self.toolbar_requested(cx)
            && !self.format_bar_open()
            && !self.app.read(cx).markdown_mode;
        if self.link_editor.is_none() && !floating {
            return None;
        }
        let state = self.input.read(cx);
        let range = self
            .link_editor
            .as_ref()
            .map_or_else(|| state.selected_range(), |editor| editor.range.clone());
        let start = state.range_to_bounds(&(range.start..range.start))?;
        let end = state.range_to_bounds(&(range.end..range.end))?;
        let input_bounds = state.input_bounds();
        let center_x = if start.origin.y == end.origin.y {
            (start.origin.x + end.origin.x) / 2.
        } else {
            input_bounds.center().x
        };
        let edges = self
            .composer_bounds
            .get()
            .map_or((input_bounds.left(), input_bounds.right()), |bounds| {
                (bounds.left(), bounds.right())
            });
        let width = match self.link_editor {
            Some(_) => format_toolbar::link_width(),
            None => format_toolbar::bar_width(),
        };
        let placement = format_toolbar::place(center_x, start.origin.y, edges, width);
        let element = match &self.link_editor {
            Some(editor) => format_toolbar::render(
                placement,
                format_toolbar::Mode::Link {
                    text: editor.text.as_ref(),
                    field: &editor.field,
                    refused: editor.refused,
                    on_apply: Rc::new(move |window, cx| {
                        composer
                            .update(cx, |this, cx| this.apply_link(window, cx))
                            .ok();
                    }),
                },
            ),
            None => {
                let state_of = |button| ButtonState::enabled(self.format_state(button, &range));
                let mut overlay = |button| match button {
                    FormatButton::FontSize => {
                        self.render_format_popup(FormatPopup::FontSize, None, cx)
                    }
                    _ => None,
                };
                format_toolbar::render(
                    placement,
                    format_toolbar::Mode::Bar {
                        state: &state_of,
                        on_press: Rc::new(move |button, window, cx| {
                            composer
                                .update(cx, |this, cx| this.press_format(button, window, cx))
                                .ok();
                        }),
                        overlay: &mut overlay,
                    },
                )
            }
        };
        Some(element)
    }
    pub(super) fn format_press_handler(
        &self,
        cx: &mut Context<Self>,
    ) -> format_toolbar::PressHandler {
        let composer = cx.weak_entity();
        Rc::new(move |button, window, cx| {
            composer
                .update(cx, |this, cx| this.press_format(button, window, cx))
                .ok();
        })
    }
    pub(super) fn format_bar_fit(&self) -> format_toolbar::BarFit {
        let toggle_width = if self.post_layout() {
            COMPOSER_BUTTON_SIZE
        } else {
            0.
        };
        let available = self.composer_bounds.get().map_or(f32::INFINITY, |bounds| {
            f32::from(bounds.size.width) - 2. * (COMPOSER_BUTTON_INSET + 1.) - toggle_width
        });
        format_toolbar::fit_groups(available, &format_toolbar::BAR_GROUPS)
    }
    pub(super) fn render_format_overlay(
        &self,
        button: FormatButton,
        overflow: &[Vec<FormatButton>],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match button {
            FormatButton::Table => self.render_table_picker(cx),
            FormatButton::TableInsertLine => self.render_table_menu(TableLineMenu::Insert, cx),
            FormatButton::TableRemoveLine => self.render_table_menu(TableLineMenu::Remove, cx),
            FormatButton::Highlight | FormatButton::FontColor | FormatButton::FontSize => {
                let popup = match button {
                    FormatButton::Highlight => FormatPopup::Highlight,
                    FormatButton::FontColor => FormatPopup::FontColor,
                    _ => FormatPopup::FontSize,
                };
                let cell = self.cell_format(window, cx);
                self.render_format_popup(popup, cell.as_ref(), cx)
            }
            FormatButton::ParagraphStyle => {
                self.render_format_popup(FormatPopup::ParagraphStyle, None, cx)
            }
            FormatButton::More if self.format_overflow => {
                let selection = self.selection(cx);
                let cell = self.cell_format(window, cx);
                let state_of = |button| self.button_state(button, &selection, cell.as_ref());
                let on_press = self.format_press_handler(cx);
                let mut overlay = |button| self.render_format_overlay(button, &[], window, cx);
                let menu = format_toolbar::render_overflow_menu(
                    overflow,
                    &state_of,
                    on_press,
                    &mut overlay,
                );
                Some(self.render_overflow_surface(menu, cx))
            }
            _ => None,
        }
    }
    pub(super) fn render_format_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let selection = self.selection(cx);
        let cell = self.cell_format(window, cx);
        let state_of = |button| self.button_state(button, &selection, cell.as_ref());
        let on_press = self.format_press_handler(cx);
        let fit = self.format_bar_fit();
        let mut overlay = |button| self.render_format_overlay(button, &fit.overflow, window, cx);
        let row = format_toolbar::render_format_bar(&fit, &state_of, on_press, &mut overlay);
        v_flex()
            .debug_selector(|| COMPOSER_FORMAT_BAR_TAG.into())
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .p(px(COMPOSER_BUTTON_INSET))
                    .child(row.flex_1().min_w_0())
                    .children(self.render_announcement_toggle(cx)),
            )
            .child(
                div()
                    .debug_selector(|| COMPOSER_FORMAT_DIVIDER_TAG.into())
                    .w_full()
                    .h(px(1.))
                    .bg(theme::border()),
            )
            .into_any_element()
    }
}

fn formats_cell_text(button: FormatButton) -> bool {
    matches!(
        button,
        FormatButton::Bold
            | FormatButton::Italic
            | FormatButton::Underline
            | FormatButton::Strike
            | FormatButton::Superscript
            | FormatButton::Subscript
            | FormatButton::SizeSmall
            | FormatButton::SizeNormal
            | FormatButton::SizeLarge
            | FormatButton::FontSize
            | FormatButton::Code
            | FormatButton::Highlight
            | FormatButton::FontColor
            | FormatButton::ClearFormatting
    )
}

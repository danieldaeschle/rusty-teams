use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::Duration;

use gpui_kit::component::input::{
    Copy, Cut, Paste, SelectAll, TextDecoration, TextDecorationCollection, TextareaMode,
};
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::*;
use serde::Deserialize;
use teams_core::{LineKind, MarkKind};

use super::Composer;
use crate::app_state::AppEvent;
use crate::i18n::tr;
use crate::theme;

const CHECK_DELAY: Duration = Duration::from_millis(250);
const SUGGESTED_WORDS: usize = 5;

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = composer, no_json)]
pub struct ReplaceMisspelled {
    pub range: Range<usize>,
    pub word: String,
    pub replacement: String,
}

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = composer, no_json)]
pub struct AddToDictionary {
    pub word: String,
}

pub(super) struct Spelling {
    decorations: TextDecorationCollection<TextareaMode>,
    misspelled: Vec<(Range<usize>, String)>,
    suggestions: HashMap<String, Vec<String>>,
    cursor: usize,
    selection: Range<usize>,
    copyable: bool,
    editable: bool,
    task: Option<Task<()>>,
    _events: Subscription,
}

impl Spelling {
    pub(super) fn new(
        decorations: TextDecorationCollection<TextareaMode>,
        app: &Entity<crate::app_state::AppState>,
        cx: &mut Context<Composer>,
    ) -> Self {
        let events = cx.subscribe(app, |this, _, event: &AppEvent, cx| {
            if matches!(event, AppEvent::Spellcheck) {
                this.spelling.suggestions.clear();
                this.schedule_spellcheck(cx);
            }
        });
        Spelling {
            decorations,
            misspelled: Vec::new(),
            suggestions: HashMap::new(),
            cursor: 0,
            selection: 0..0,
            copyable: false,
            editable: true,
            task: None,
            _events: events,
        }
    }
}

fn overlaps(range: &Range<usize>, others: &[Range<usize>]) -> bool {
    others
        .iter()
        .any(|other| range.start < other.end && other.start < range.end)
}

fn misspelled_style() -> HighlightStyle {
    HighlightStyle {
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(theme::red()),
            wavy: true,
        }),
        ..Default::default()
    }
}

impl Composer {
    pub(super) fn track_spelling_input(&mut self, cx: &mut Context<Self>) {
        let state = self.input.read(cx);
        let capabilities = state.context_menu_capabilities();
        let cursor = state.cursor();
        self.spelling.selection = state.selected_range();
        self.spelling.copyable = capabilities.is_copyable();
        self.spelling.editable = capabilities.is_editable();
        if cursor != self.spelling.cursor {
            self.spelling.cursor = cursor;
            if self.previous_value == self.input.read(cx).value().as_str() {
                self.schedule_spellcheck(cx);
            }
        }
    }

    fn unchecked_ranges(&self, cx: &App) -> Vec<Range<usize>> {
        let mut ranges: Vec<Range<usize>> = self
            .draft
            .marks()
            .iter()
            .filter(|mark| matches!(mark.kind, MarkKind::Code | MarkKind::Link(_)))
            .map(|mark| mark.range.clone())
            .collect();
        ranges.extend(
            self.draft
                .line_ranges()
                .into_iter()
                .zip(self.draft.lines())
                .filter(|(_, kind)| matches!(kind, LineKind::Code(_)))
                .map(|(range, _)| range),
        );
        ranges.extend(self.input.read(cx).tokens().iter().map(|span| span.range()));
        ranges
    }

    fn clear_spelling(&mut self, cx: &mut Context<Self>) {
        self.spelling.task = None;
        if !self.spelling.misspelled.is_empty() {
            self.spelling.misspelled.clear();
            self.spelling.decorations.set(Vec::new(), cx);
        }
    }

    pub(super) fn schedule_spellcheck(&mut self, cx: &mut Context<Self>) {
        let (enabled, speller, own_words) = {
            let spellcheck = &self.app.read(cx).spellcheck;
            (
                spellcheck.enabled,
                spellcheck.speller.clone(),
                spellcheck.own_words.clone(),
            )
        };
        if !enabled {
            self.clear_spelling(cx);
            return;
        }
        let Some(speller) = speller else {
            self.app.update(cx, |state, cx| state.ensure_speller(cx));
            return;
        };
        let state = self.input.read(cx);
        let text = state.value().to_string();
        let cursor = state.cursor();
        let unchecked = self.unchecked_ranges(cx);
        let known: HashSet<String> = self.spelling.suggestions.keys().cloned().collect();
        self.spelling.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let checked_text = text.clone();
            let (misspelled, suggestions) = cx
                .background_spawn(async move {
                    let misspelled: Vec<(Range<usize>, String)> = speller
                        .misspelled(&text, &own_words)
                        .into_iter()
                        .filter(|range| range.end != cursor && !overlaps(range, &unchecked))
                        .map(|range| (range.clone(), text[range].to_owned()))
                        .collect();
                    let mut nearest: Vec<&(Range<usize>, String)> = misspelled
                        .iter()
                        .filter(|(_, word)| !known.contains(word))
                        .collect();
                    nearest.sort_by_key(|(range, _)| range.start.abs_diff(cursor));
                    let mut suggestions = HashMap::new();
                    for (_, word) in nearest {
                        if suggestions.len() == SUGGESTED_WORDS {
                            break;
                        }
                        if !suggestions.contains_key(word) {
                            suggestions.insert(word.clone(), speller.suggestions(word));
                        }
                    }
                    (misspelled, suggestions)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.input.read(cx).value().as_str() != checked_text {
                    return;
                }
                this.spelling
                    .suggestions
                    .retain(|word, _| misspelled.iter().any(|(_, known)| known == word));
                this.spelling.suggestions.extend(suggestions);
                let decorations = misspelled
                    .iter()
                    .map(|(range, _)| TextDecoration::new(range.clone(), misspelled_style()))
                    .collect();
                this.spelling.decorations.set(decorations, cx);
                this.spelling.misspelled = misspelled;
            })
            .ok();
        }));
    }

    fn misspelled_at(&self, selection: &Range<usize>) -> Option<(Range<usize>, String)> {
        let text = &self.previous_value;
        self.spelling
            .misspelled
            .iter()
            .find(|(range, word)| {
                range.start <= selection.start
                    && selection.end <= range.end
                    && text.get(range.clone()) == Some(word.as_str())
            })
            .cloned()
    }

    pub(super) fn spelling_menu(&self, menu: NativeMenu, cx: &App) -> NativeMenu {
        let mut menu = menu;
        let spelling = &self.spelling;
        let target = if spelling.selection.is_empty() {
            spelling.cursor..spelling.cursor
        } else {
            spelling.selection.clone()
        };
        if let Some((range, word)) = self.misspelled_at(&target).filter(|_| spelling.editable) {
            let suggestions = match spelling.suggestions.get(&word) {
                Some(cached) => cached.clone(),
                None => self.app.read(cx).spellcheck.suggestions(&word),
            };
            if suggestions.is_empty() {
                menu = menu.menu_with_disabled(
                    tr("composer.spelling.no_suggestions"),
                    true,
                    Box::new(AddToDictionary { word: word.clone() }),
                );
            }
            for replacement in suggestions {
                menu = menu.menu(
                    replacement.clone(),
                    Box::new(ReplaceMisspelled {
                        range: range.clone(),
                        word: word.clone(),
                        replacement,
                    }),
                );
            }
            menu = menu
                .separator()
                .menu(
                    tr("composer.spelling.add_to_dictionary"),
                    Box::new(AddToDictionary { word }),
                )
                .separator();
        }
        menu.menu_with_disabled(
            tr("composer.menu.cut"),
            !(spelling.editable && spelling.copyable),
            Box::new(Cut),
        )
        .menu_with_disabled(tr("composer.menu.copy"), !spelling.copyable, Box::new(Copy))
        .menu_with_disabled(
            tr("composer.menu.paste"),
            !spelling.editable,
            Box::new(Paste),
        )
        .separator()
        .menu(tr("composer.menu.select_all"), Box::new(SelectAll))
    }

    pub(super) fn replace_misspelled(
        &mut self,
        action: &ReplaceMisspelled,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.input.read(cx).value();
        if current.get(action.range.clone()) != Some(action.word.as_str()) {
            return;
        }
        let end = action.range.start + action.replacement.len();
        self.input.update(cx, |state, cx| {
            state.apply_edits(
                &[(action.range.clone(), action.replacement.clone())],
                window,
                cx,
            );
            state.set_selected_range(end..end, cx);
        });
    }

    pub(super) fn add_to_dictionary(&mut self, action: &AddToDictionary, cx: &mut Context<Self>) {
        let word = action.word.clone();
        self.app
            .update(cx, |state, cx| state.add_spellcheck_word(&word, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::overlaps;

    #[test]
    fn code_and_links_hide_the_words_they_touch() {
        assert!(overlaps(&(2..6), &[5..9, 20..24]));
        assert!(!overlaps(&(2..5), &[5..9, 20..24]));
        assert!(!overlaps(&(2..6), &[]));
    }
}

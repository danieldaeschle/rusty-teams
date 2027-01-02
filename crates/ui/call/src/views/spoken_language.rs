use app_ui_kit::spoken::read_text;
use calling::{RecordingKind, SPOKEN_LANGUAGES};
use gpui_kit::component::IndexPath;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::v_flex;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::call::recording_menu::RecordAction;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 400.;

#[derive(Clone)]
pub struct SpokenLanguage {
    tag: &'static str,
    name: &'static str,
    english: &'static str,
}

impl SearchableListItem for SpokenLanguage {
    type Value = &'static str;

    fn title(&self) -> SharedString {
        self.name.into()
    }

    fn value(&self) -> &&'static str {
        &self.tag
    }

    fn matches(&self, query: &str) -> bool {
        let query = query.to_lowercase();
        [self.name, self.english]
            .iter()
            .any(|name| name.to_lowercase().contains(&query))
    }
}

pub type LanguageSelect = SelectState<SearchableVec<SpokenLanguage>>;

/// The languages Teams transcribes, with `selected` picked.
pub fn language_select(
    selected: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<LanguageSelect> {
    let languages: Vec<SpokenLanguage> = SPOKEN_LANGUAGES
        .iter()
        .map(|(tag, name, english)| SpokenLanguage { tag, name, english })
        .collect();
    let index = languages
        .iter()
        .position(|language| Some(language.tag) == selected)
        .map(|row| IndexPath::default().row(row));
    cx.new(|cx| SelectState::new(SearchableVec::new(languages), index, window, cx).searchable(true))
}

pub fn language_section(select: &Entity<LanguageSelect>) -> Div {
    let title = tr("calls.record.spoken_language");
    v_flex()
        .gap(px(8.))
        .child(
            div()
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_muted())
                .child(title.clone()),
        )
        .child(Select::new(select).accessibility_label(title).w_full())
}

/// Runs `picked` for every language the user picks while the select lives.
pub fn on_language(
    select: &Entity<LanguageSelect>,
    cx: &mut App,
    picked: impl Fn(&'static str, &mut App) + 'static,
) {
    cx.subscribe(
        select,
        move |_, event: &SelectEvent<SearchableVec<SpokenLanguage>>, cx| {
            if let SelectEvent::Confirm(Some(tag)) = event {
                picked(tag, cx);
            }
        },
    )
    .detach();
}

/// Like Teams, asks for the language everybody speaks before a recording or transcription starts.
pub fn open_start_dialog(
    app: &Entity<AppState>,
    kind: RecordingKind,
    window: &mut Window,
    cx: &mut App,
) {
    let select = language_select(Some(app.read(cx).call_spoken_language()), window, cx);
    let app = app.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let (app, picked) = (app.clone(), select.clone());
        let start_picked = std::rc::Rc::new(move |cx: &mut App| {
            if let Some(tag) = picked.read(cx).selected_value().copied() {
                app.update(cx, |state, cx| state.start_call_recording(kind, tag, cx));
            }
        });
        let on_enter = start_picked.clone();
        let cancel = Button::new("recording-language-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let start = Button::new("recording-language-start")
            .label(tr("calls.record.start"))
            .primary()
            .on_click(move |_, window, cx| {
                start_picked(cx);
                window.close_dialog(cx);
            });
        let detail = tr("calls.record.spoken_language_detail");
        dialog
            .title(RecordAction::Start(kind).label())
            .accessibility_description(detail.clone())
            .w(px(DIALOG_WIDTH))
            .on_ok(move |_, _, cx| {
                on_enter(cx);
                true
            })
            .child(
                v_flex()
                    .id("recording-language")
                    .gap(px(12.))
                    .child(language_section(&select))
                    .child(
                        read_text("spoken-language-detail", detail)
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted()),
                    ),
            )
            .footer(DialogFooter::new().child(cancel).child(start))
    });
}

/// Step 1 of turning on Facilitator when transcription is not running yet.
pub fn open_facilitator_start_dialog(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let app = app.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let app = app.clone();
        let detail = tr("calls.facilitator.start_detail");
        let dismiss = Button::new("facilitator-start-dismiss")
            .label(tr("calls.facilitator.dismiss"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let app_for_ok = app.clone();
        let start = Button::new("facilitator-start-confirm")
            .label(tr("calls.record.start"))
            .primary()
            .on_click(move |_, window, cx| {
                let app = app.clone();
                window.close_dialog(cx);
                open_facilitator_language_dialog(&app, window, cx);
            });
        dialog
            .title(tr("calls.facilitator.start_title"))
            .accessibility_description(detail.clone())
            .w(px(DIALOG_WIDTH))
            .on_ok(move |_, window, cx| {
                window.close_dialog(cx);
                open_facilitator_language_dialog(&app_for_ok, window, cx);
                false
            })
            .child(
                read_text("facilitator-start-detail", detail)
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted()),
            )
            .footer(DialogFooter::new().child(dismiss).child(start))
    });
}

/// Step 2 of turning on Facilitator: pick the spoken language for transcription.
pub fn open_facilitator_language_dialog(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let select = language_select(Some(app.read(cx).call_spoken_language()), window, cx);
    let app = app.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let (app, picked) = (app.clone(), select.clone());
        let confirm_picked = std::rc::Rc::new(move |cx: &mut App| {
            if let Some(tag) = picked.read(cx).selected_value().copied() {
                app.update(cx, |state, cx| {
                    state.set_call_facilitator(true, Some(tag), cx)
                });
            }
        });
        let on_enter = confirm_picked.clone();
        let cancel = Button::new("facilitator-language-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let confirm = Button::new("facilitator-language-confirm")
            .label(tr("calls.facilitator.confirm"))
            .primary()
            .on_click(move |_, window, cx| {
                confirm_picked(cx);
                window.close_dialog(cx);
            });
        dialog
            .title(tr("calls.facilitator.language_title"))
            .w(px(DIALOG_WIDTH))
            .on_ok(move |_, _, cx| {
                on_enter(cx);
                true
            })
            .child(
                v_flex()
                    .id("facilitator-language")
                    .gap(px(12.))
                    .child(language_section(&select)),
            )
            .footer(DialogFooter::new().child(cancel).child(confirm))
    });
}

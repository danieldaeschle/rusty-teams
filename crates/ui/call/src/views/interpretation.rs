//! Meetings with interpreters: the notice about them and the choice of the language to hear.

use app_ui_kit::spoken::SpokenControl as _;
use calling::{Interpretation, SPOKEN_LANGUAGES};
use gpui_kit::component::IndexPath;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::call_banner::{banner_buttons, banner_text, call_banner, close_button};
use super::call_health::dark_text;
use super::call_organizer::pill;
use crate::app_state::AppState;
use crate::call::CallModel;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 400.;

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeardLanguage {
    group: Option<String>,
    name: String,
}

impl SearchableListItem for HeardLanguage {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.name.clone().into()
    }

    fn value(&self) -> &Option<String> {
        &self.group
    }
}

/// The language in its own words, without a region the label does not name.
fn language_name(label: &str) -> Option<String> {
    let exact = SPOKEN_LANGUAGES
        .iter()
        .find(|(tag, ..)| tag.eq_ignore_ascii_case(label))
        .map(|(_, name, _)| (*name).to_owned());
    exact.or_else(|| {
        let (_, name, _) = SPOKEN_LANGUAGES.iter().find(|(tag, ..)| {
            let language = tag.split('-').next().unwrap_or_default();
            language.eq_ignore_ascii_case(label)
        })?;
        Some(name.split(" (").next().unwrap_or(name).to_owned())
    })
}

/// The original sound first, then the languages by name, as in Teams.
fn heard_languages(
    interpretation: &Interpretation,
    name_of: impl Fn(&str) -> String,
) -> Vec<HeardLanguage> {
    let mut languages: Vec<HeardLanguage> = interpretation
        .groups()
        .iter()
        .map(|group| HeardLanguage {
            group: Some(group.id.clone()),
            name: language_name(&group.label).unwrap_or_else(|| name_of(&group.label)),
        })
        .collect();
    languages.sort_by_key(|language| language.name.to_lowercase());
    languages.insert(
        0,
        HeardLanguage {
            group: None,
            name: tr("calls.interpretation.original"),
        },
    );
    languages
}

pub(super) fn interpretation_banner(
    app: &Entity<AppState>,
    model: &CallModel,
) -> Option<AnyElement> {
    let interpretation = &model.interpretation;
    if model.interpretation_told
        || !interpretation.is_offered()
        || interpretation.chosen().is_some()
        || model.connected_since.is_none()
    {
        return None;
    }
    let (choose, close) = (app.clone(), app.clone());
    let text = format!(
        "{} - {}",
        tr("calls.interpretation.available"),
        tr("calls.interpretation.choose_detail")
    );
    Some(
        call_banner("call-interpretation-banner", theme::amber(), dark_text())
            .child(banner_text(text))
            .child(
                banner_buttons()
                    .child(
                        pill(
                            "call-interpretation-choose",
                            tr("calls.interpretation.choose"),
                            true,
                        )
                        .on_press(move |_, window, cx| {
                            open_interpretation_dialog(&choose, window, cx)
                        }),
                    )
                    .child(
                        close_button("call-interpretation-close").on_press(move |_, _, cx| {
                            close.update(cx, |state, cx| state.close_interpretation_notice(cx))
                        }),
                    ),
            )
            .into_any_element(),
    )
}

pub fn open_interpretation_dialog(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let state = app.read(cx);
    let Some(call) = state.call.as_ref() else {
        return;
    };
    let interpretation = &call.model.interpretation;
    let languages = heard_languages(interpretation, |label| {
        state.translation.language_name(label)
    });
    let chosen = interpretation.chosen().map(|group| &group.id);
    let index = languages
        .iter()
        .position(|language| language.group.as_ref() == chosen)
        .map(|row| IndexPath::default().row(row));
    let select = cx.new(|cx| SelectState::new(SearchableVec::new(languages), index, window, cx));
    let app = app.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let (app, picked) = (app.clone(), select.clone());
        let listen = std::rc::Rc::new(move |cx: &mut App| {
            if let Some(group) = picked.read(cx).selected_value().cloned() {
                app.update(cx, |state, cx| state.listen_to_call_language(group, cx));
            }
        });
        let on_enter = listen.clone();
        let cancel = Button::new("interpretation-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let save = Button::new("interpretation-save")
            .label(tr("common.save"))
            .primary()
            .on_click(move |_, window, cx| {
                listen(cx);
                window.close_dialog(cx);
            });
        dialog
            .title(tr("calls.interpretation.title"))
            .w(px(DIALOG_WIDTH))
            .on_ok(move |_, _, cx| {
                on_enter(cx);
                true
            })
            .child(
                v_flex()
                    .id("interpretation")
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_muted())
                            .child(tr("calls.interpretation.listen_in")),
                    )
                    .child(Select::new(&select).w_full()),
            )
            .footer(DialogFooter::new().child(cancel).child(save))
    });
}

#[cfg(test)]
mod tests {
    use calling::Interpretation;
    use serde_json::json;

    use super::heard_languages;

    #[test]
    fn the_original_sound_comes_first_and_the_languages_have_names() {
        let mut interpretation = Interpretation::default();
        let group = |label: &str| json!({"id": label, "label": label});
        interpretation.apply(
            &json!({
                "meetingCapability": {"interpretationEnabled": true},
                "meetingGroups": {"groups": {"languageGroup": [group("pt-br"), group("de"), group("xx")]}},
            }),
            "",
            "",
        );
        let languages = heard_languages(&interpretation, |label| {
            assert_eq!(label, "xx");
            "XX".to_owned()
        });
        let names: Vec<_> = (languages.iter().skip(1))
            .map(|one| (one.group.as_deref().unwrap(), one.name.as_str()))
            .collect();
        assert_eq!(languages[0].group, None);
        assert_eq!(
            names,
            [
                ("de", "Deutsch"),
                ("pt-br", "Português (Brasil)"),
                ("xx", "XX")
            ]
        );
    }
}

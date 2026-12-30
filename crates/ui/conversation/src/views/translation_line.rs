use std::rc::Rc;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::h_flex;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::rows::MessageRow;
use crate::theme;
use crate::translation::TranslationLine;

const LINE_SIZE: f32 = 11.;
const LINE_GAP: f32 = 10.;

pub type LineAction = Rc<dyn Fn(&mut App)>;

#[derive(Clone)]
pub struct TranslationActions {
    pub translate: LineAction,
    pub never: Option<LineAction>,
}

fn line_link(id: ElementId, label: String, color: Hsla, action: LineAction) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .text_color(color)
        .hover(|link| link.underline())
        .button_named(label.clone())
        .child(label)
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            action(cx)
        })
}

pub fn translation_line(
    row: &MessageRow,
    actions: Option<&TranslationActions>,
) -> Option<AnyElement> {
    let line = row.translation.as_ref()?;
    let link_id = |name: &str| ElementId::Name(format!("translation-{name}-{}", row.key).into());
    let base = h_flex()
        .gap(px(LINE_GAP))
        .text_size(px(LINE_SIZE))
        .text_color(theme::text_muted());
    let element = match line {
        TranslationLine::Offer { language, .. } => base
            .children(actions.map(|actions| {
                line_link(
                    link_id("translate"),
                    tr("translation.translate"),
                    theme::accent_text(),
                    actions.translate.clone(),
                )
            }))
            .children(actions.and_then(|actions| {
                actions.never.clone().map(|never| {
                    line_link(
                        link_id("never"),
                        tr_with("translation.never", &[("language", language.as_str())]),
                        theme::text_muted(),
                        never,
                    )
                })
            })),
        TranslationLine::Working => base.child(translation_words(line)),
        TranslationLine::Failed => {
            base.child(translation_words(line))
                .children(actions.map(|actions| {
                    line_link(
                        link_id("retry"),
                        tr("common.retry"),
                        theme::accent_text(),
                        actions.translate.clone(),
                    )
                }))
        }
        TranslationLine::Translated {
            showing_original, ..
        } => {
            let toggle = if *showing_original {
                tr("translation.see_translation")
            } else {
                tr("translation.see_original")
            };
            base.child(
                h_flex()
                    .gap(px(4.))
                    .child(translation_words(line))
                    .child("\u{b7}")
                    .children(actions.map(|actions| {
                        line_link(
                            link_id("toggle"),
                            toggle.to_owned(),
                            theme::accent_text(),
                            actions.translate.clone(),
                        )
                    })),
            )
        }
    };
    Some(element.into_any_element())
}

/// What the line says besides its links.
pub(super) fn translation_words(line: &TranslationLine) -> String {
    match line {
        TranslationLine::Offer { .. } => String::new(),
        TranslationLine::Working => tr("translation.working"),
        TranslationLine::Failed => tr("translation.failed"),
        TranslationLine::Translated {
            showing_original: true,
            ..
        } => tr("translation.showing_original"),
        TranslationLine::Translated {
            language: Some(language),
            ..
        } => tr_with(
            "translation.translated_from",
            &[("language", language.as_str())],
        ),
        TranslationLine::Translated { language: None, .. } => tr("translation.translated"),
    }
}

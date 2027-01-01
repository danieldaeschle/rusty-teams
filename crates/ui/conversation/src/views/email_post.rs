//! A post that was sent to the channel by email: who got it, and the way to the original.

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::*;
use teams_core::{EmailDetails, PolicyRule};

use super::attachments::FileActions;
use super::shared_tab::download_label;
use super::widgets::icon;
use crate::i18n::{tr, tr_with};
use crate::rows::MessageRow;
use crate::theme;

pub const EMAIL_ORIGINAL_TAG: &str = "email-post/original";
/// Emails come from this kind of app when Teams knows no sender in the organization.
const EMAIL_SENDER_PREFIX: &str = "integration:";
const BUTTON_PADDING: f32 = 6.;
const ICON_RATIO: f32 = 0.5;

pub(super) fn recipients_words(email: &EmailDetails) -> Option<String> {
    if email.recipients.is_empty() {
        return None;
    }
    let names = email.recipients.join(", ");
    let count = email.others.to_string();
    let key = match email.others {
        0 => "email_post.to",
        1 => "email_post.to_one_more",
        _ => "email_post.to_more",
    };
    Some(tr_with(key, &[("names", &names), ("count", &count)]))
}

pub(super) fn recipients_line(row: &MessageRow) -> Option<Div> {
    let words = recipients_words(row.email.as_ref()?)?;
    Some(
        div()
            .min_w_0()
            .truncate()
            .text_size(theme::text_caption())
            .text_color(theme::text_muted())
            .child(words),
    )
}

/// In place of the picture of a sender whom Teams does not know.
pub(super) fn email_avatar(row: &MessageRow, size: f32) -> Option<AnyElement> {
    row.email.as_ref()?;
    let app = row.application_id.as_deref();
    let app = app.map(|id| id.strip_prefix("28:").unwrap_or(id));
    let unknown =
        row.sender_id.is_none() && app.is_none_or(|id| id.starts_with(EMAIL_SENDER_PREFIX));
    unknown.then(|| {
        div()
            .size(px(size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(theme::surface_raised())
            .child(icon(
                IconName::Mail,
                (size * ICON_RATIO).round(),
                theme::text_soft(),
            ))
            .into_any_element()
    })
}

/// Teams offers no download of an email whose file type a rule blocks.
pub fn offers_original(row: &MessageRow) -> bool {
    let blocked = (row.policy_mark).is_some_and(|mark| mark.rule == PolicyRule::FileType);
    !row.deleted
        && !blocked
        && (row.email.as_ref()).is_some_and(|email| email.original_url.is_some())
}

pub(super) fn original_button(row: &MessageRow, actions: Option<&FileActions>) -> Option<Div> {
    let actions = actions.filter(|_| offers_original(row))?;
    let activate = actions.activate.clone();
    let progress = download_label(actions.states.first().and_then(Option::as_ref));
    let label = tr("email_post.view_original");
    let button = h_flex()
        .id(ElementId::Name(format!("{}-email", row.key).into()))
        .debug_selector(|| EMAIL_ORIGINAL_TAG.into())
        .gap(px(6.))
        .px(px(BUTTON_PADDING))
        .py(px(4.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_soft())
        .hover(|button| {
            button
                .bg(theme::row_hover())
                .text_color(theme::text_strong())
        })
        .button_named(label.clone())
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            activate(0, cx)
        })
        .child(icon(IconName::Mail, 16., theme::text_soft()))
        .child(label);
    Some(
        h_flex()
            .mx(px(-BUTTON_PADDING))
            .gap(px(8.))
            .items_center()
            .child(button)
            .children(progress.map(|progress| {
                div()
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(progress)
            })),
    )
}

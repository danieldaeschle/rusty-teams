use std::rc::Rc;
use std::sync::Arc;

use app_ui_kit::spoken::{read_heading, read_text};
use chrono::{DateTime, Local, Utc};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use mcp::MeetingProposal;
use store::Store;

use super::proposal_parts::{CardAction, age_label, card_button};
use crate::agent_api::{self, meetings};
use crate::i18n::{tr, tr_with};
use crate::theme;

pub const MEETING_PROPOSAL_CARD: &str = "calendar/meeting-proposal";
const CARD_MARGIN: f32 = 12.;
const CARD_PADDING: f32 = 12.;
const CARD_GAP: f32 = 6.;
const CARD_RADIUS: f32 = 10.;
const DESCRIPTION_LINES: usize = 3;

pub fn when_label(start: DateTime<Utc>, end: DateTime<Utc>) -> String {
    let (start, end) = (start.with_timezone(&Local), end.with_timezone(&Local));
    let day = |time: DateTime<Local>| crate::format::weekday_date_label(time.date_naive());
    let end_text = if end.date_naive() == start.date_naive() {
        crate::format::clock_label(&end)
    } else {
        format!("{} {}", day(end), crate::format::clock_label(&end))
    };
    format!(
        "{} {} - {end_text}",
        day(start),
        crate::format::clock_label(&start)
    )
}

fn description_excerpt(description: &str) -> Option<String> {
    let lines: Vec<&str> = description
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let mut excerpt = lines[..lines.len().min(DESCRIPTION_LINES)].join("\n");
    if lines.len() > DESCRIPTION_LINES {
        excerpt.push_str(" ...");
    }
    Some(excerpt)
}

fn card(store: &Arc<Store>, proposal: &MeetingProposal, now: DateTime<Utc>) -> Div {
    let (create_store, discard_store) = (store.clone(), store.clone());
    let agent = agent_api::agent_label(proposal.agent.as_deref());
    let draft = &proposal.draft;
    let (create_id, discard_id) = (proposal.id.clone(), proposal.id.clone());
    let create: CardAction =
        Rc::new(move |_, cx| meetings::create_meeting(&create_store, &create_id, cx));
    let discard: CardAction =
        Rc::new(move |_, cx| meetings::discard_meeting(&discard_store, &discard_id, cx));
    v_flex()
        .flex_none()
        .mx(px(CARD_MARGIN))
        .mt(px(CARD_MARGIN))
        .p(px(CARD_PADDING))
        .gap(px(CARD_GAP))
        .rounded(px(CARD_RADIUS))
        .bg(theme::row_hover())
        .debug_selector(|| MEETING_PROPOSAL_CARD.into())
        .child(
            read_heading(
                "proposal-title",
                tr_with(
                    "meeting_proposal.proposes",
                    &[
                        ("agent", &agent),
                        ("age", &age_label(proposal.created_at, now)),
                    ],
                ),
            )
            .text_size(theme::text_small())
            .text_color(theme::accent_text()),
        )
        .child(
            read_text("proposal-subject", draft.subject.clone())
                .text_size(theme::text_body())
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            read_text("proposal-when", when_label(draft.start, draft.end))
                .text_size(theme::text_label()),
        )
        .child(
            read_text(
                "proposal-invites",
                tr_with(
                    "meeting_proposal.invites",
                    &[("names", &draft.attendees.join(", "))],
                ),
            )
            .text_size(theme::text_small())
            .text_color(theme::text_muted()),
        )
        .children(description_excerpt(&draft.description).map(|excerpt| {
            read_text("proposal-description", excerpt)
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .whitespace_normal()
        }))
        .child(
            h_flex()
                .pt(px(2.))
                .gap(px(8.))
                .child(card_button(
                    "meeting-proposal-create",
                    tr("common.create"),
                    theme::accent(),
                    theme::on_accent(),
                    create,
                ))
                .child(card_button(
                    "meeting-proposal-discard",
                    tr("proposal.discard"),
                    theme::surface_raised(),
                    theme::text(),
                    discard,
                )),
        )
}

pub fn meeting_proposal_cards(store: &Arc<Store>, cx: &App) -> Vec<AnyElement> {
    let now = Utc::now();
    meetings::pending_meetings(store, cx)
        .iter()
        .map(|proposal| {
            card(store, proposal, now)
                .id(SharedString::from(proposal.id.clone()))
                .into_any_element()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::description_excerpt;

    #[test]
    fn long_descriptions_show_three_lines() {
        assert_eq!(description_excerpt("  \n"), None);
        assert_eq!(
            description_excerpt("a\n\nb\nc\nd").as_deref(),
            Some("a\nb\nc ...")
        );
    }
}

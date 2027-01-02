//! The people who ask to join, on the page of a team.

use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_text};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::manage_team_requests::{JoinAnswer, RequestsLoad};
use teams_core::{JoinCandidate, JoinRefusal};

use super::avatar::person_avatar;
use super::manage_team_page::{no_match, notice};
use crate::app_state::AppState;
use crate::data::Directory;
use crate::i18n::{tr, tr_with};
use crate::manage_team::ManageTeam;
use crate::theme;

const ROW_HEIGHT: f32 = 52.;
const AVATAR_SIZE: f32 = 32.;
const SPONSOR_WIDTH: f32 = 180.;
const ANSWER_WIDTH: f32 = 240.;

pub(super) fn answer_all_buttons(app: &Entity<AppState>, team: &ManageTeam) -> Div {
    let nobody = team.requests.open().is_empty();
    let (accepting, denying) = (app.clone(), app.clone());
    let team_name = team.team_name.clone();
    h_flex()
        .flex_none()
        .gap(px(8.))
        .child(
            Button::new("team-accept-all")
                .debug_selector(|| "manage-team/accept-all".into())
                .primary()
                .disabled(nobody)
                .label(tr("team_page.accept_all"))
                .on_click(move |_, _, cx| {
                    accepting.update(cx, |state, cx| state.answer_all_join_requests(true, cx))
                }),
        )
        .child(
            Button::new("team-deny-all")
                .debug_selector(|| "manage-team/deny-all".into())
                .outline()
                .disabled(nobody)
                .label(tr("team_page.deny_all"))
                .on_click(move |_, window, cx| confirm_deny_all(&denying, &team_name, window, cx)),
        )
}

fn confirm_deny_all(app: &Entity<AppState>, team_name: &str, window: &mut Window, cx: &mut App) {
    let app = app.clone();
    let text = tr_with("team_page.deny_all_text", &[("team", team_name)]);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let app = app.clone();
        let cancel = Button::new("deny-all-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let deny = Button::new("deny-all-confirm")
            .debug_selector(|| "manage-team/deny-all-confirm".into())
            .danger()
            .label(tr("team_page.deny_all"))
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| state.answer_all_join_requests(false, cx));
                window.close_dialog(cx);
            });
        alert
            .title(tr("team_page.deny_all_title"))
            .description(text.clone())
            .footer(DialogFooter::new().child(cancel).child(deny))
            .on_ok(|_, _, _| false)
    });
}

pub(super) fn requests_body(
    app: &Entity<AppState>,
    team: &ManageTeam,
    query: &str,
    directory: &Directory,
) -> Vec<AnyElement> {
    let text = match &team.requests.load {
        RequestsLoad::Loading => tr("team_page.loading"),
        RequestsLoad::Failed => tr("team_page.requests_failed"),
        RequestsLoad::Loaded(people) if people.is_empty() => tr("team_page.no_requests"),
        RequestsLoad::Loaded(_) => {
            let people = team.requests.matching(query);
            if people.is_empty() {
                let text = tr_with("team_page.no_match", &[("query", query.trim())]);
                return vec![no_match(text).into_any_element()];
            } else {
                let rows = people
                    .into_iter()
                    .map(|person| request_row(app, team, person, directory));
                return vec![v_flex().w_full().children(rows).into_any_element()];
            }
        }
    };
    vec![notice(text).into_any_element()]
}

pub(super) fn answer_text(answer: JoinAnswer, name: &str) -> String {
    let refusal = match answer {
        JoinAnswer::Accepted => return tr("team_page.request_accepted"),
        JoinAnswer::Denied => return tr("team_page.request_denied"),
        JoinAnswer::Refused(refusal) => refusal,
    };
    match refusal {
        JoinRefusal::TeamFull => tr("team_page.request_team_full"),
        JoinRefusal::NotAllowed => tr("team_page.request_not_allowed"),
        JoinRefusal::AlreadyMember => tr_with("team_page.request_member", &[("name", name)]),
        JoinRefusal::Gone => tr_with("team_page.request_gone", &[("name", name)]),
        JoinRefusal::Other => tr("team_page.request_failed"),
    }
}

fn sponsor_label(sponsors: &[String]) -> Option<String> {
    match sponsors {
        [] => None,
        [only] => Some(only.clone()),
        [first, others @ ..] => Some(format!("{first}, +{}", others.len())),
    }
}

fn request_row(
    app: &Entity<AppState>,
    team: &ManageTeam,
    person: &JoinCandidate,
    directory: &Directory,
) -> Div {
    let subtitle: Vec<&str> = [&person.job_title, &person.location]
        .into_iter()
        .filter_map(|text| text.as_deref())
        .collect();
    let small = |text: String| {
        div()
            .truncate()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(text)
    };
    let mri = &person.user_mri;
    let answer = match team.requests.answers.get(mri) {
        Some(answer) => read_text(
            SharedString::from(format!("join-answer-{mri}")),
            answer_text(*answer, &person.name),
        )
        .text_size(theme::text_small())
        .text_color(theme::text_soft())
        .into_any_element(),
        None => {
            answer_buttons(app, person, team.requests.on_the_way.contains(mri)).into_any_element()
        }
    };
    let sponsors = SharedString::from(person.sponsors.join(", "));
    let requested_by = if sponsors.is_empty() {
        String::new()
    } else {
        counted(&tr("team_page.requested_by"), &sponsors)
    };
    let spoken = joined([person.name.clone(), subtitle.join(", "), requested_by]);
    h_flex()
        .w_full()
        .min_h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(8.))
        .py(px(6.))
        .gap(px(12.))
        .items_center()
        .rounded(px(8.))
        .hover(|row| row.bg(theme::row_hover()))
        .child(div().flex_none().size(px(AVATAR_SIZE)).child(person_avatar(
            directory,
            Some(&person.user_id),
            &person.name,
            AVATAR_SIZE,
        )))
        .child(
            v_flex()
                .id(SharedString::from(format!("join-request-{mri}")))
                .text_reading(spoken)
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_body())
                        .text_color(theme::text())
                        .child(person.name.clone()),
                )
                .when(!subtitle.is_empty(), |column| {
                    column.child(small(subtitle.join(", ")))
                }),
        )
        .child(
            v_flex()
                .id(SharedString::from(format!("join-sponsors-{mri}")))
                .flex_none()
                .w(px(SPONSOR_WIDTH))
                .children(sponsor_label(&person.sponsors).map(|label| {
                    v_flex()
                        .child(small(tr("team_page.requested_by")))
                        .child(small(label).text_color(theme::text_soft()))
                }))
                .when(person.sponsors.len() > 1, |column| {
                    column.tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(sponsors.clone())
                            .build(window, cx)
                    })
                }),
        )
        .child(
            h_flex()
                .flex_none()
                .w(px(ANSWER_WIDTH))
                .justify_end()
                .child(answer),
        )
}

fn answer_buttons(app: &Entity<AppState>, person: &JoinCandidate, waiting: bool) -> Div {
    let button = |id: &str, label: &str, accept: bool| {
        let (app, mri) = (app.clone(), person.user_mri.clone());
        let selector = format!("manage-team/{id}/{}", person.name);
        Button::new(SharedString::from(format!("join-{id}-{mri}")))
            .debug_selector(move || selector)
            .small()
            .disabled(waiting)
            .label(tr(label))
            .accessibility_label(counted(&tr(label), &person.name))
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| state.answer_join_request(&mri, accept, cx))
            })
    };
    h_flex()
        .gap(px(8.))
        .child(button("accept", "team_page.accept", true).primary())
        .child(button("deny", "team_page.deny", false).outline())
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, px, size};

    use crate::layout_guard::frames::{collect, mount};
    use crate::manage_team::MembersLoad;

    #[gpui_kit::test]
    fn one_person_is_accepted_and_the_rest_denied(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        app.update(&mut visual, |state, cx| {
            let channel = state.sidebar.teams[0].channels[0].id.clone();
            assert!(state.open_join_requests(&channel, cx));
        });
        collect(&mut visual, None);
        for tag in [
            "manage-team/accept/Nora Feldmann",
            "manage-team/deny-all",
            "manage-team/deny-all-confirm",
        ] {
            let bounds = visual.debug_bounds(tag);
            let bounds = bounds.unwrap_or_else(|| panic!("{tag} is on screen"));
            visual.simulate_click(bounds.center(), Modifiers::default());
            collect(&mut visual, None);
        }
        app.read_with(&visual, |state, _| {
            let page = state.manage_team.as_ref().expect("the page is open");
            assert!(page.requests.open().is_empty());
            let MembersLoad::Loaded(members) = &page.members else {
                panic!("the demo has members");
            };
            let is_member = |name: &str| members.iter().any(|member| member.name == name);
            assert!(is_member("Nora Feldmann"));
            assert!(!is_member("Paul Winter"));
        });
    }
}

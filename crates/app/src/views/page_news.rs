//! Says what just happened on the page of a team or on "Join a team". Nothing is drawn.

use app_ui_kit::spoken::{announcement, counted};
use gpui_kit::*;
use state::join_teams::JoinStep;
use state::manage_team_requests::JoinAnswer;
use state::page_news::PageNews;

use super::join_team_page::join_label;
use super::manage_team_requests::answer_text;
use super::manage_team_tags::people_count;
use crate::app_state::AppState;
use crate::i18n::tr;

pub(super) fn page_news(state: &AppState) -> Vec<AnyElement> {
    let news = state.page_news.iter();
    news.map(|(number, news)| announcement(("page-news", *number), words(news)).into_any_element())
        .collect()
}

fn words(news: &PageNews) -> String {
    match news {
        PageNews::RequestsAnswered(people) => answers_words(people),
        PageNews::TeamCode(code) => {
            let code = code.clone().unwrap_or_else(|| tr("activity.removed"));
            counted(&tr("team_page.team_code"), code)
        }
        PageNews::JoiningTeam(team, JoinStep::Failed) => counted(team, tr("join_team.failed")),
        PageNews::JoiningTeam(team, step) => counted(team, join_label(Some(*step))),
        PageNews::JoiningWithCode(JoinStep::Failed) => tr("join_team.code_failed"),
        PageNews::JoiningWithCode(step) => {
            counted(&tr("join_team.with_code"), join_label(Some(*step)))
        }
    }
}

/// The same outcome for several people is said once, with how many they are.
fn answers_words(people: &[(String, JoinAnswer)]) -> String {
    let mut outcomes: Vec<(String, Vec<&str>)> = Vec::new();
    for (name, answer) in people {
        let text = answer_text(*answer, name);
        match outcomes.iter_mut().find(|(known, _)| *known == text) {
            Some((_, names)) => names.push(name),
            None => outcomes.push((text, vec![name])),
        }
    }
    let said = outcomes
        .into_iter()
        .map(|(text, names)| match names.as_slice() {
            [name] if text.contains(name) => text,
            [name] => counted(name, text),
            names => counted(&people_count(names.len() as u32), text),
        });
    said.collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use state::manage_team_requests::JoinAnswer;
    use teams_core::JoinRefusal::{AlreadyMember, TeamFull};

    use super::answers_words;
    use crate::i18n::locale_test_lock;

    #[test]
    fn each_outcome_is_said_once_and_a_person_by_name() {
        let _english = locale_test_lock();
        let answers = |answers: [JoinAnswer; 3]| {
            let names = ["Nora", "Paul", "Lea"].map(str::to_owned);
            answers_words(&names.into_iter().zip(answers).collect::<Vec<_>>())
        };
        let member = JoinAnswer::Refused(AlreadyMember);
        assert_eq!(
            answers([member, member, JoinAnswer::Accepted]),
            "Nora is already a member. Paul is already a member. Lea: You accepted the request."
        );
        let full = answers([JoinAnswer::Refused(TeamFull); 3]);
        assert!(full.starts_with("3 people: This team is full."), "{full}");
    }
}

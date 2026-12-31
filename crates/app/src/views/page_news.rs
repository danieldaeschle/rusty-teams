//! Says what just happened on the page of a team or on "Join a team". Nothing is drawn. It is no
//! part of these pages, because joining a team closes the page.

use app_ui_kit::spoken::{announcement, counted};
use gpui_kit::*;
use state::join_teams::JoinStep;
use state::manage_team_requests::JoinAnswer;
use state::page_news::PageNews;
use teams_core::JoinRefusal;

use super::join_team_page::join_label;
use super::manage_team_requests::answer_text;
use super::manage_team_tags::people_count;
use crate::app_state::AppState;
use crate::i18n::tr;

pub(super) struct PageNewsView {
    app: Entity<AppState>,
    shown: Vec<u64>,
    _observation: Subscription,
}

impl PageNewsView {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        // The state changes all the time, its news rarely.
        let observation = cx.observe(&app, |this, app, cx| {
            let numbers = app.read(cx).page_news.iter().map(|(number, _)| *number);
            let numbers: Vec<u64> = numbers.collect();
            if this.shown != numbers {
                this.shown = numbers;
                cx.notify();
            }
        });
        Self {
            app,
            shown: Vec::new(),
            _observation: observation,
        }
    }
}

impl Render for PageNewsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let news = self.app.read(cx).page_news.iter();
        div().absolute().children(
            news.map(|(number, news)| announcement(("page-news", *number), words(news)))
                .collect::<Vec<_>>(),
        )
    }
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
    let mut outcomes: Vec<(JoinAnswer, Vec<&str>)> = Vec::new();
    for (name, answer) in people {
        let known = outcomes.iter_mut().find(|(known, _)| known == answer);
        match known.filter(|_| !names_the_person(*answer)) {
            Some((_, names)) => names.push(name),
            None => outcomes.push((*answer, vec![name])),
        }
    }
    let said = outcomes
        .into_iter()
        .map(|(answer, names)| match names.as_slice() {
            [name] if names_the_person(answer) => answer_text(answer, name),
            [name] => counted(name, answer_text(answer, name)),
            names => counted(
                &people_count(names.len() as u32),
                answer_text(answer, names[0]),
            ),
        });
    said.collect::<Vec<_>>().join(" ")
}

/// Whether the text of the answer has the name in it already.
fn names_the_person(answer: JoinAnswer) -> bool {
    use JoinRefusal::{AlreadyMember, Gone};
    matches!(answer, JoinAnswer::Refused(AlreadyMember | Gone))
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
            let names = ["Nora", "Thi", "Lea"].map(str::to_owned);
            answers_words(&names.into_iter().zip(answers).collect::<Vec<_>>())
        };
        let member = JoinAnswer::Refused(AlreadyMember);
        assert_eq!(
            answers([member, member, JoinAnswer::Accepted]),
            "Nora is already a member. Thi is already a member. Lea: You accepted the request."
        );
        let full = JoinAnswer::Refused(TeamFull);
        let mixed = answers([JoinAnswer::Accepted, full, member]);
        assert!(mixed.contains("Thi: This team is full."), "{mixed}");
        let full = answers([full; 3]);
        assert!(full.starts_with("3 people: This team is full."), "{full}");
    }
}

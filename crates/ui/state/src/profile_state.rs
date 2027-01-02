use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::*;
use teams_core::{NameAnswers, NameDetails, PersonProfile};

use crate::app_state::{AppEvent, AppState, Selection};
use crate::data::existing_one_on_one;
use crate::demo_profiles;
use crate::notice::short_error;
use crate::profile_model::is_stale;

#[derive(Default)]
pub struct ProfileEntry {
    pub profile: Option<Arc<PersonProfile>>,
    pub fetching: bool,
    pub failed: bool,
    fetched_at: Option<Instant>,
    pub name: NameDetails,
    name_asked_at: Option<Instant>,
    /// How many saves of the pronouns and of the recording were started.
    saves: [u32; 2],
}

/// What the user changes on their own card.
#[derive(Clone)]
enum NameChange {
    Pronouns(String),
    Recording(Option<Arc<[u8]>>),
}

impl NameChange {
    fn index(&self) -> usize {
        match self {
            NameChange::Pronouns(_) => 0,
            NameChange::Recording(_) => 1,
        }
    }

    /// The notice when it was not saved.
    fn failed(&self) -> &'static str {
        match self {
            NameChange::Pronouns(_) => "profile_card.pronouns_not_saved",
            NameChange::Recording(Some(_)) => "profile_card.recording_not_saved",
            NameChange::Recording(None) => "profile_card.recording_not_deleted",
        }
    }
}

impl ProfileEntry {
    fn start_save(&mut self, change: &NameChange) -> u32 {
        let count = &mut self.saves[change.index()];
        *count += 1;
        *count
    }

    /// A later save can be answered first; what the earlier one sent is over then.
    fn take_saved(&mut self, change: NameChange, number: u32) {
        if self.saves[change.index()] != number {
            return;
        }
        match change {
            NameChange::Pronouns(text) => self.name.pronouns = (!text.is_empty()).then_some(text),
            NameChange::Recording(file) => self.name.recording = file,
        }
    }

    fn is_fresh(&self, now: Instant) -> bool {
        self.profile.is_some() && self.fetched_at.is_some_and(|at| !is_stale(at, now))
    }

    /// Takes what arrived. What failed stays as it was, its reasons come back and the next card
    /// asks again. What was never read cannot be changed: it would replace something unseen.
    fn take_name(&mut self, answers: teams_core::Result<NameAnswers>) -> Vec<String> {
        let mut failed = Vec::new();
        match answers {
            Ok(answers) => {
                match answers.pronouns {
                    Ok(pronouns) => {
                        self.name.pronouns = pronouns;
                        self.name.allowed.pronouns = answers.allowed.pronouns;
                    }
                    Err(error) => failed.push(short_error(&error)),
                }
                match answers.recording {
                    Ok(recording) => {
                        self.name.recording = recording;
                        self.name.allowed.recording = answers.allowed.recording;
                    }
                    Err(error) => failed.push(short_error(&error)),
                }
            }
            Err(error) => failed.push(short_error(&error)),
        }
        if !failed.is_empty() {
            self.name_asked_at = None;
        }
        failed
    }
}

pub struct ProfileRequest {
    pub user_id: String,
    pub anchor: Point<Pixels>,
}

pub type ProfileCache = HashMap<String, ProfileEntry>;

impl AppState {
    pub fn open_profile_card(
        &mut self,
        user_id: &str,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.profile_request = Some(ProfileRequest {
            user_id: user_id.to_owned(),
            anchor,
        });
        self.request_profile(user_id, false, cx);
        self.request_name_details(user_id, cx);
        self.request_avatars(vec![user_id.to_owned()], cx);
        cx.emit(AppEvent::Profile);
        cx.notify();
    }

    /// Opens the source behind a number in the answer of a bot.
    pub fn open_citation(&mut self, link: &str, anchor: Point<Pixels>, cx: &mut Context<Self>) {
        let citation =
            teams_core::citation_of_link(link).and_then(|(conversation, message, number)| {
                let record = self.store.message(conversation, message).ok()??;
                let notes =
                    teams_core::BotNotes::from_attachments(&teams_core::attachments(&record))?;
                (notes.citations.into_iter()).find(|citation| citation.number == number)
            });
        if let Some(citation) = citation {
            self.citation_request = Some((citation, anchor));
            cx.emit(AppEvent::Citation);
        }
    }

    pub fn take_profile_request(&mut self) -> Option<ProfileRequest> {
        self.profile_request.take()
    }

    pub fn request_profile(&mut self, user_id: &str, force: bool, cx: &mut Context<Self>) {
        let now = Instant::now();
        let entry = self.profiles.entry(user_id.to_owned()).or_default();
        if entry.fetching || (!force && entry.is_fresh(now)) {
            return;
        }
        let owned_id = user_id.to_owned();
        let receiver = if self.mode.demo {
            crate::runtime::spawn(demo_profiles::load(owned_id.clone()))
        } else if let Some(engine) = self.engine.clone() {
            let id = owned_id.clone();
            crate::runtime::spawn(async move {
                engine
                    .person_profile(&id)
                    .await
                    .map_err(|error| short_error(&error))
            })
        } else if let Some(session) = self.personal_session.clone() {
            let display_name = crate::people::resolve_names(self, std::slice::from_ref(&owned_id))
                .remove(&owned_id)
                .filter(|name| {
                    !name.trim().is_empty()
                        && !name.trim().eq_ignore_ascii_case(store::UNKNOWN_USER_NAME)
                })
                .or_else(|| {
                    existing_one_on_one(&self.sidebar.chats, self.directory.me.as_ref(), &owned_id)
                        .map(|chat| chat.title.clone())
                        .filter(|title| {
                            !title.trim().is_empty()
                                && !title.trim().eq_ignore_ascii_case(store::UNKNOWN_USER_NAME)
                        })
                });
            let entry = self.profiles.entry(owned_id.clone()).or_default();
            entry.profile = Some(Arc::new(PersonProfile {
                user_id: owned_id.clone(),
                display_name: display_name.clone(),
                job_title: None,
                department: None,
                company: None,
                office_location: None,
                email: None,
                user_principal_name: None,
                work_phones: Vec::new(),
                mobile_phone: None,
                manager: None,
                direct_reports: Vec::new(),
                calendar: Default::default(),
                availability: None,
                status_message: None,
                status_mentions: Vec::new(),
                out_of_office: None,
                work_location: None,
            }));
            entry.fetching = false;
            entry.failed = false;
            entry.fetched_at = Some(now);
            self.changed(cx);
            if let Some(name) = display_name.filter(|name| !name.trim().is_empty()) {
                let target_id = owned_id.clone();
                let query = name.clone();
                cx.spawn(async move |this, cx| {
                    let found = crate::runtime::spawn(async move {
                        chatsvc::personal::search_people(&session, &query).await
                    })
                    .await;
                    let Ok(Ok(people)) = found else {
                        return;
                    };
                    let Some(person) = people.into_iter().find(|p| {
                        p.user_id == target_id || p.aliases.iter().any(|alias| alias == &target_id)
                    }) else {
                        return;
                    };
                    let _ =
                        this.update(cx, |state, cx| {
                            let email = person.email.clone();
                            let company = person.organization.clone();
                            if email.is_none() && company.is_none() {
                                return;
                            }
                            let entry = state.profiles.entry(target_id.clone()).or_default();
                            let mut profile =
                                entry.profile.as_deref().cloned().unwrap_or_else(|| {
                                    PersonProfile {
                                        user_id: target_id.clone(),
                                        display_name: Some(person.display_name.clone()),
                                        job_title: None,
                                        department: None,
                                        company: None,
                                        office_location: None,
                                        email: None,
                                        user_principal_name: None,
                                        work_phones: Vec::new(),
                                        mobile_phone: None,
                                        manager: None,
                                        direct_reports: Vec::new(),
                                        calendar: Default::default(),
                                        availability: None,
                                        status_message: None,
                                        status_mentions: Vec::new(),
                                        out_of_office: None,
                                        work_location: None,
                                    }
                                });
                            if profile.email.is_none() {
                                profile.email = email;
                            }
                            if profile.company.is_none() {
                                profile.company = company;
                            }
                            entry.profile = Some(Arc::new(profile));
                            state.changed(cx);
                        });
                })
                .detach();
            }
            return;
        } else {
            entry.failed = true;
            self.changed(cx);
            return;
        };
        entry.fetching = true;
        entry.failed = false;
        self.changed(cx);
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err("cancelled".to_owned()));
            this.update(cx, |state, cx| state.finish_profile(&owned_id, result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_profile(
        &mut self,
        user_id: &str,
        result: Result<PersonProfile, String>,
        cx: &mut Context<Self>,
    ) {
        let entry = self.profiles.entry(user_id.to_owned()).or_default();
        entry.fetching = false;
        match result {
            Ok(profile) => {
                let related: Vec<String> = profile
                    .manager
                    .iter()
                    .chain(&profile.direct_reports)
                    .map(|person| person.id.clone())
                    .collect();
                entry.profile = Some(Arc::new(profile));
                entry.failed = false;
                entry.fetched_at = Some(Instant::now());
                self.request_avatars(related, cx);
            }
            Err(_) => entry.failed = true,
        }
        self.changed(cx);
    }

    /// Apart from the profile, which chats load too: only the card shows these, and it does not
    /// wait for them.
    pub fn request_name_details(&mut self, user_id: &str, cx: &mut Context<Self>) {
        let now = Instant::now();
        let entry = self.profiles.entry(user_id.to_owned()).or_default();
        if entry.name_asked_at.is_some_and(|at| !is_stale(at, now)) {
            return;
        }
        if self.mode.demo {
            entry.name = demo_profiles::name_details(user_id);
            entry.name_asked_at = Some(now);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        entry.name_asked_at = Some(now);
        let id = user_id.to_owned();
        let wanted = id.clone();
        let receiver = crate::runtime::spawn(async move { engine.name_details(&wanted).await });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else { return };
            this.update(cx, |state, cx| {
                let entry = state.profiles.entry(id).or_default();
                // Something was saved meanwhile, so this may be from before.
                if entry.name_asked_at != Some(now) {
                    return;
                }
                let failed = entry.take_name(result);
                for error in failed {
                    state
                        .diagnostics
                        .record(format!("profile card name: {error}"));
                }
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Saves the own pronouns; empty ones are removed. Answers whether that worked.
    pub fn save_my_pronouns(&mut self, pronouns: String, cx: &mut Context<Self>) -> Task<bool> {
        let pronouns = pronouns.split_whitespace().collect::<Vec<_>>().join(" ");
        self.save_my_name(NameChange::Pronouns(pronouns), cx)
    }

    /// Saves how the user says their name; `None` removes it. Answers whether that worked.
    pub fn save_my_recorded_name(
        &mut self,
        recording: Option<Arc<[u8]>>,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        self.save_my_name(NameChange::Recording(recording), cx)
    }

    fn save_my_name(&mut self, change: NameChange, cx: &mut Context<Self>) -> Task<bool> {
        let Some(my_id) = self.directory.me.as_ref().map(|me| me.user_id.clone()) else {
            return Task::ready(false);
        };
        let Some(engine) = self.chat_action_engine(cx) else {
            return Task::ready(false);
        };
        let id = my_id.clone();
        let number = (self.profiles.entry(id.clone()).or_default()).start_save(&change);
        let sent = change.clone();
        let saved = engine.map(|engine| {
            crate::runtime::spawn(async move {
                match sent {
                    NameChange::Pronouns(text) => engine.save_pronouns(&my_id, &text).await,
                    NameChange::Recording(file) => engine.save_recorded_name(file.as_deref()).await,
                }
            })
        });
        let (done, told) = tokio::sync::oneshot::channel();
        // Detached: the card must show the result when the dialog was closed before it arrived.
        cx.spawn(async move |this, cx| {
            let answer = match saved {
                Some(saved) => match saved.await {
                    Ok(answer) => answer.map_err(|error| short_error(&error)),
                    Err(_) => Err("cancelled".to_owned()),
                },
                // The demo has nobody to ask.
                None => Ok(()),
            };
            this.update(cx, |state, cx| match &answer {
                Ok(()) => {
                    let demo = state.mode.demo;
                    let entry = state.profiles.entry(id).or_default();
                    entry.take_saved(change, number);
                    // The demo would forget what was saved.
                    entry.name_asked_at = demo.then(Instant::now);
                    state.changed(cx);
                }
                Err(error) => {
                    let failed = change.failed();
                    state.diagnostics.record(format!("{failed}: {error}"));
                    state.raise_notice(app_base::ui_locale::tr(failed), None, cx);
                }
            })
            .ok();
            done.send(answer.is_ok()).ok();
        })
        .detach();
        cx.background_executor()
            .spawn(async move { told.await.unwrap_or(false) })
    }

    pub fn copy_profile_email(&mut self, email: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(email.to_owned()));
        self.raise_notice(
            app_base::ui_locale::tr("state.profile.email_copied"),
            None,
            cx,
        );
    }

    pub fn open_chat_with(&mut self, user_id: &str, cx: &mut Context<Self>) {
        let times_left = self.times_left;
        self.with_one_on_one(user_id, cx, move |state, chat_id, cx| {
            state.show_started_chat(Selection::Chat(chat_id.to_owned()), times_left, cx)
        });
    }

    /// A chat that is ready only after the user went to another org waits there for them.
    fn show_started_chat(&mut self, chat: Selection, times_left: usize, cx: &mut Context<Self>) {
        if self.times_left == times_left {
            self.show_conversation(chat, cx);
        } else {
            self.select(chat, cx);
        }
    }

    /// Teams starts a 1:1 call from the profile card; the 1:1 chat is the call thread.
    pub fn call_person(&mut self, user_id: &str, with_video: bool, cx: &mut Context<Self>) {
        self.with_one_on_one(user_id, cx, move |state, chat_id, cx| {
            if with_video {
                state.start_chat_video_call(chat_id, cx);
            } else {
                state.start_chat_call(chat_id, cx);
            }
        });
    }

    fn with_one_on_one(
        &mut self,
        user_id: &str,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &str, &mut Context<Self>) + 'static,
    ) {
        let existing =
            existing_one_on_one(&self.sidebar.chats, self.directory.me.as_ref(), user_id)
                .map(|chat| chat.id.clone());
        if let Some(chat_id) = existing {
            then(self, &chat_id, cx);
            return;
        }
        if self.mode.read_only {
            self.raise_notice(
                app_base::ui_locale::tr("state.read_only.chat_not_created"),
                None,
                cx,
            );
            return;
        }
        let Some(engine) = self.engine.clone() else {
            self.raise_notice(
                app_base::ui_locale::tr("state.profile.no_chat_yet"),
                None,
                cx,
            );
            return;
        };
        let user_id = user_id.to_owned();
        let receiver = crate::runtime::spawn(async move {
            engine
                .create_one_on_one(&user_id)
                .await
                .map_err(|error| short_error(&error))
        });
        cx.spawn(async move |this, cx| {
            let outcome = receiver
                .await
                .unwrap_or_else(|_| Err(app_base::ui_locale::tr("state.cancelled")));
            this.update(cx, |state, cx| match outcome {
                Ok(chat_id) => {
                    state.reload_sidebar(cx);
                    then(state, &chat_id, cx);
                }
                Err(reason) => state.raise_notice(
                    app_base::ui_locale::tr_with(
                        "state.profile.chat_open_failed",
                        &[("reason", &reason)],
                    ),
                    None,
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod name_tests {
    use super::{Instant, NameAnswers, NameChange, ProfileEntry};
    use teams_core::NameRules;

    #[test]
    fn an_earlier_save_that_is_answered_late_changes_nothing() {
        let mut entry = ProfileEntry::default();
        let [first, second] = ["She/Her", "They/Them"].map(|text| {
            let change = NameChange::Pronouns(text.to_owned());
            (entry.start_save(&change), change)
        });
        let recording = NameChange::Recording(Some(b"RIFF".as_slice().into()));
        let number = entry.start_save(&recording);
        entry.take_saved(second.1, second.0);
        entry.take_saved(first.1, first.0);
        entry.take_saved(recording, number);
        assert_eq!(entry.name.pronouns.as_deref(), Some("They/Them"));
        assert!(entry.name.recording.is_some());
    }

    #[test]
    fn a_failed_answer_keeps_what_the_card_showed() {
        let refused = || chatsvc::Error::UnexpectedAnswer("refused".to_owned());
        let asked = Some(Instant::now());
        let mut entry = ProfileEntry {
            name_asked_at: asked,
            ..ProfileEntry::default()
        };
        let all = NameAnswers {
            pronouns: Ok(Some("She/Her".to_owned())),
            recording: Ok(Some(b"RIFF".as_slice().into())),
            allowed: NameRules {
                pronouns: true,
                recording: true,
            },
        };
        // Nobody may replace what the card could not read.
        let unread = NameAnswers {
            pronouns: Err(refused()),
            recording: Ok(None),
            allowed: all.allowed,
        };
        entry.take_name(Ok(unread));
        assert!(!entry.name.allowed.pronouns && entry.name.allowed.recording);
        entry.name_asked_at = asked;
        assert!(entry.take_name(Ok(all)).is_empty());
        assert_eq!(entry.name_asked_at, asked);
        let half = NameAnswers {
            pronouns: Err(refused()),
            recording: Ok(None),
            allowed: Default::default(),
        };
        assert_eq!(entry.take_name(Ok(half)).len(), 1);
        assert_eq!(entry.name.pronouns.as_deref(), Some("She/Her"));
        assert_eq!(entry.name.recording, None);
        assert_eq!(entry.name_asked_at, None, "the next card asks again");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};

    use crate::app_state::{AppEvent, AppState, Mode, Selection};

    #[gpui_kit::test]
    fn a_chat_started_in_an_org_the_user_left_does_not_take_them_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let chat = |id: &str| Selection::Chat(id.to_owned());
        let mut asks = cx.events::<AppEvent, _>(&app);
        let mut asked_to_show = || {
            std::iter::from_fn(|| asks.try_recv().ok())
                .any(|event| matches!(event, AppEvent::ShowConversation))
        };
        app.update(cx, |state, cx| {
            state.show_started_chat(chat("ada"), state.times_left, cx)
        });
        assert!(asked_to_show());

        app.update(cx, |state, cx| {
            let asked = state.times_left;
            state.set_shown(false, cx);
            state.show_started_chat(chat("ben"), asked, cx);
            assert!(state.selection == Some(chat("ben")));
        });
        assert!(!asked_to_show());
    }
}

//! What the user sets on their own profile card: the pronouns and how they say their name.

use std::sync::Arc;
use std::time::Duration;

use app_ui_kit::spoken::{announcement, joined, read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::voice_messages::{LONGEST_NAME, Purpose, VoiceRecording};
use teams_core::PRONOUNS_LENGTH;

use super::avatar::person_avatar;
use super::name_voice::NameVoice;
use super::profile_card::{pronouns_box, said_letters};
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;

const DIALOG_WIDTH: f32 = 500.;
const GAP: f32 = 12.;
/// Teams' examples, which it offers in English only.
const EXAMPLES: [&str; 3] = ["They/Them", "She/Her", "He/Him"];
const LEARN_MORE: &str = "https://go.microsoft.com/fwlink/?linkid=2295965";
/// Teams' preview of the card in both windows.
const PREVIEW_WIDTH: f32 = 340.;
const PREVIEW_PHOTO: f32 = 72.;
const ROUND_BUTTON: f32 = 80.;
const ROUND_ICON: f32 = 32.;
const RECORDER_HEIGHT: f32 = 170.;
const TICK: Duration = Duration::from_millis(250);
/// Stop appears where start was, so the second click of a double click lands on it.
const SHORTEST: Duration = Duration::from_millis(500);

fn hint(key: &'static str) -> Stateful<Div> {
    read_text(key, tr(key))
        .text_size(theme::text_small())
        .text_color(theme::text_soft())
}

/// The own card as others see it. Only to look at: the dialog says what was saved.
fn card_preview(
    app: &AppState,
    pronouns: Option<String>,
    progress: Option<f32>,
    beside: Option<Button>,
) -> Div {
    let me = app.directory.me.as_ref();
    let id = me.map(|me| me.user_id.as_str());
    let name = me.map_or_else(String::new, |me| me.display_name.clone());
    let profile = id.and_then(|id| app.profiles.get(id)?.profile.as_deref());
    let work = [
        profile.and_then(|profile| profile.job_title.clone()),
        profile.and_then(|profile| profile.department.clone()),
    ];
    let said = progress.map_or_else(Vec::new, |progress| said_letters(&name, progress));
    h_flex()
        .debug_selector(|| "name-preview".into())
        .self_center()
        .w(px(PREVIEW_WIDTH))
        .max_w_full()
        .p(px(GAP))
        .gap(px(GAP))
        .rounded(px(8.))
        .bg(theme::surface())
        .child(person_avatar(&app.directory, id, &name, PREVIEW_PHOTO))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .gap(px(4.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(StyledText::new(name).with_highlights(said)),
                        )
                        .children(beside),
                )
                .children(
                    pronouns
                        .map(|pronouns| h_flex().child(pronouns_box().truncate().child(pronouns))),
                )
                .children(work.into_iter().flatten().map(|line| {
                    div()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(theme::text_soft())
                        .child(line)
                })),
        )
}

/// The pronouns as they were saved.
fn saved_pronouns(app: &AppState) -> Option<String> {
    let me = app.directory.me.as_ref()?;
    app.profiles.get(&me.user_id)?.name.pronouns.clone()
}

/// What both dialogs offer when something was saved.
fn saved_footer(busy: bool, undo: impl Fn(&mut Window, &mut App) + 'static) -> DialogFooter {
    DialogFooter::new()
        .child(
            Button::new("name-undo")
                .debug_selector(|| "name-undo".into())
                .label(tr("state.label.undo"))
                .disabled(busy)
                .on_click(move |_, window, cx| undo(window, cx)),
        )
        .child(
            Button::new("name-done")
                .debug_selector(|| "name-done".into())
                .primary()
                .label(tr("common.done"))
                .on_click(|_, window, cx| window.close_dialog(cx)),
        )
}

pub(super) struct PronounsForm {
    app: Entity<AppState>,
    before: String,
    /// Saved: what Undo puts back.
    replaced: Option<String>,
    focus: FocusHandle,
    input: Entity<InputState>,
    saving: Option<Task<()>>,
    _changes: Subscription,
}

impl PronounsForm {
    fn new(
        app: Entity<AppState>,
        before: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("profile_card.pronouns_field"))
                .default_value(before.clone())
        });
        let changes = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => this.submit(window, cx),
            _ => {}
        });
        PronounsForm {
            app,
            before,
            replaced: None,
            focus: cx.focus_handle(),
            input,
            saving: None,
            _changes: changes,
        }
    }

    fn typed(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    fn can_save(&self, cx: &App) -> bool {
        let typed = self.typed(cx);
        self.saving.is_none()
            && self.replaced.is_none()
            && typed != self.before
            && !is_too_long(&typed)
    }

    fn add_example(&mut self, example: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = format!("{} {example}", self.typed(cx)).trim().to_owned();
        self.input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// The dialog stays as it is until the pronouns are saved, so a failure loses nothing.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_save(cx) {
            return;
        }
        let typed = self.typed(cx);
        // A button that turns off loses the keyboard to the page behind.
        self.input.update(cx, |input, cx| input.focus(window, cx));
        self.write(typed, window, cx, |form, typed, window, cx| {
            form.replaced = Some(std::mem::replace(&mut form.before, typed));
            window.focus(&form.focus, cx);
        });
    }

    /// Puts the old pronouns back and returns to the text, as Teams does.
    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.replaced.clone().filter(|_| self.saving.is_none()) else {
            return;
        };
        window.focus(&self.focus, cx);
        self.write(old, window, cx, |form, old, window, cx| {
            form.replaced = None;
            form.before = old.clone();
            form.input.update(cx, |input, cx| {
                input.set_value(old, window, cx);
                input.focus(window, cx);
            });
        });
    }

    fn write(
        &mut self,
        pronouns: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        saved: impl FnOnce(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let sent = pronouns.clone();
        let save = (self.app).update(cx, |state, cx| state.save_my_pronouns(sent, cx));
        self.saving = Some(cx.spawn_in(window, async move |form, cx| {
            let worked = save.await;
            form.update_in(cx, |form, window, cx| {
                form.saving = None;
                if worked {
                    saved(form, pronouns, window, cx);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

fn is_too_long(pronouns: &str) -> bool {
    pronouns.encode_utf16().count() > PRONOUNS_LENGTH
}

impl Render for PronounsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let typed = self.typed(cx);
        let too_long = is_too_long(&typed);
        let form = v_flex()
            .id("pronouns-form")
            .debug_selector(|| "pronouns-form".into())
            .track_focus(&self.focus)
            .gap(px(GAP));
        let app = self.app.read(cx);
        if self.replaced.is_some() {
            let saved = saved_pronouns(app);
            let news = [
                tr("profile_card.card_updated"),
                saved.clone().unwrap_or_default(),
            ];
            return form
                .child(card_preview(app, saved, None, None))
                .child(announcement("pronouns-news", joined(news)));
        }
        // As in Teams, the tag stands there before anything is typed.
        let shown = match typed.is_empty() {
            true => tr("profile_card.pronouns"),
            false => typed,
        };
        let preview = card_preview(app, Some(shown), None, None);
        let english = app_base::ui_locale::active_language() == "en";
        form.child(hint("profile_card.pronouns_hint"))
            .child(preview)
            .child(Input::new(&self.input).aria_label(tr("profile_card.pronouns_field")))
            .when(too_long, |form| {
                let limit = PRONOUNS_LENGTH.to_string();
                form.child(
                    read_news(
                        "pronouns-too-long",
                        tr_with("profile_card.pronouns_too_long", &[("count", &limit)]),
                    )
                    .text_size(theme::text_small())
                    .text_color(theme::red_soft()),
                )
            })
            .when(english, |form| {
                form.child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(hint("profile_card.pronouns_examples"))
                        .children(EXAMPLES.map(|example| {
                            Button::new(example)
                                .debug_selector(move || format!("pronouns-{example}"))
                                .label(example)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.add_example(example, window, cx)
                                }))
                        })),
                )
            })
            .child(
                h_flex().child(
                    Button::new("pronouns-learn-more")
                        .link()
                        .label(tr("profile_card.pronouns_learn_more"))
                        .on_click(|_, _, cx| app_base::open_link::open_url(cx, LEARN_MORE)),
                ),
            )
    }
}

pub(super) fn open_pronouns_form(
    app: &Entity<AppState>,
    pronouns: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = match pronouns {
        Some(_) => "profile_card.edit_pronouns",
        None => "profile_card.add_pronouns",
    };
    let app = app.clone();
    let form = cx.new(|cx| PronounsForm::new(app, pronouns.unwrap_or_default(), window, cx));
    let input = form.read(cx).input.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit = form.clone();
        let saved = form.read(cx).replaced.is_some();
        if saved {
            let footer = saved_footer(form.read(cx).saving.is_some(), move |window, cx| {
                submit.update(cx, |form, cx| form.undo(window, cx))
            });
            return dialog
                .title(tr("profile_card.card_updated"))
                .w(px(DIALOG_WIDTH))
                .child(form.clone())
                .footer(footer);
        }
        let footer = DialogFooter::new()
            .child(
                Button::new("pronouns-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("pronouns-save")
                    .debug_selector(|| "pronouns-save".into())
                    .primary()
                    .label(tr("common.save"))
                    .disabled(!form.read(cx).can_save(cx))
                    .on_click(move |_, window, cx| {
                        submit.update(cx, |form, cx| form.submit(window, cx));
                    }),
            );
        dialog
            .title(tr(title))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .footer(footer)
            .on_ok(|_, _, _| false)
    });
    window.defer(cx, move |window, cx| {
        input.update(cx, |input, cx| input.focus(window, cx));
    });
}

enum Step {
    Start,
    /// With the one from before, which stays when this one fails.
    Recording(VoiceRecording, Option<Arc<[u8]>>),
    /// The file is being written.
    Ending,
    Recorded(Arc<[u8]>),
    /// The one everybody hears now.
    Saved(Arc<[u8]>),
    /// Saved just now, so it can be undone. There was none before: only then one is recorded.
    Done(Arc<[u8]>),
}

pub(super) struct RecordedNameForm {
    app: Entity<AppState>,
    step: Step,
    voice: Entity<NameVoice>,
    focus: FocusHandle,
    saving: bool,
    _recording: Option<Task<()>>,
    _saving: Option<Task<()>>,
    _voice_changes: Subscription,
}

impl RecordedNameForm {
    fn new(app: Entity<AppState>, saved: Option<Arc<[u8]>>, cx: &mut Context<Self>) -> Self {
        let voice = cx.new(|_| NameVoice::new(app.clone()));
        let voice_changes = cx.observe(&voice, |_, _, cx| cx.notify());
        RecordedNameForm {
            app,
            step: saved.map_or(Step::Start, Step::Saved),
            voice,
            focus: cx.focus_handle(),
            saving: false,
            _recording: None,
            _saving: None,
            _voice_changes: voice_changes,
        }
    }

    /// The button that was pressed goes away, and the keyboard must not go to the page behind.
    fn go_to(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) -> Step {
        window.focus(&self.focus, cx);
        cx.notify();
        std::mem::replace(&mut self.step, step)
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.voice.update(cx, |voice, _| voice.stop());
        let recording = self.app.read(cx).record_voice(Purpose::Name);
        let before = match &self.step {
            Step::Recorded(before) => Some(before.clone()),
            _ => None,
        };
        self.go_to(Step::Recording(recording, before), window, cx);
        self._recording = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update_in(cx, |this, window, cx| {
                    cx.notify();
                    match &this.step {
                        Step::Recording(recording, _) if recording.ended() => {
                            this.end(window, cx);
                            false
                        }
                        Step::Recording(..) => true,
                        _ => false,
                    }
                });
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        }));
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.step {
            Step::Recording(recording, _) if recording.elapsed() >= SHORTEST => {
                self.end(window, cx)
            }
            _ => {}
        }
    }

    fn end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Step::Recording(recording, before) = self.go_to(Step::Ending, window, cx) else {
            return;
        };
        let clip = cx
            .background_executor()
            .spawn(async move { recording.finish() });
        cx.spawn(async move |this, cx| {
            let clip = clip.await;
            this.update(cx, |this, cx| {
                this.step = match clip {
                    Ok(clip) => Step::Recorded(clip.bytes.into()),
                    Err(error) => {
                        let text = tr_with("profile_card.recording_failed", &[("detail", &error)]);
                        (this.app).update(cx, |state, cx| state.raise_notice(text, None, cx));
                        before.map_or(Step::Start, Step::Recorded)
                    }
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Step::Recorded(recording) = &self.step else {
            return;
        };
        if !self.saving {
            self.write(Some(recording.clone()), window, cx);
        }
    }

    /// Nobody would hear it again when the dialog closes now. While it is saved, that can still
    /// fail.
    fn is_unsaved(&self) -> bool {
        match &self.step {
            Step::Recording(recording, before) => {
                before.is_some() || recording.elapsed() >= SHORTEST
            }
            Step::Ending | Step::Recorded(_) => true,
            Step::Start | Step::Saved(_) | Step::Done(_) => false,
        }
    }

    /// Asks first when a recording would be lost. The microphone does not wait for the answer.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_unsaved() {
            return true;
        }
        self.voice.update(cx, |voice, _| voice.stop());
        if matches!(self.step, Step::Recording(..)) {
            self.end(window, cx);
        }
        window.open_alert_dialog(cx, |alert, _, _| {
            let back = Button::new("recorded-name-keep")
                .debug_selector(|| "recorded-name-keep".into())
                .label(tr("conversation.details.back"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let close = Button::new("recorded-name-drop")
                .debug_selector(|| "recorded-name-drop".into())
                .label(tr("common.close"))
                .primary()
                .on_click(|_, window, cx| {
                    // The question, then the recorder under it.
                    window.close_dialog(cx);
                    window.close_dialog(cx);
                });
            alert
                .title(tr("profile_card.recording_unsaved"))
                .description(tr("profile_card.recording_unsaved_text"))
                .footer(DialogFooter::new().child(back).child(close))
                .on_ok(|_, _, _| false)
        });
        false
    }

    /// Saved, the dialog shows the card. Deleted, a new name can be recorded.
    fn write(&mut self, recording: Option<Arc<[u8]>>, window: &mut Window, cx: &mut Context<Self>) {
        self.voice.update(cx, |voice, _| voice.stop());
        self.saving = true;
        window.focus(&self.focus, cx);
        let next = recording.clone().map_or(Step::Start, Step::Done);
        let save = (self.app).update(cx, |state, cx| state.save_my_recorded_name(recording, cx));
        self._saving = Some(cx.spawn_in(window, async move |form, cx| {
            let saved = save.await;
            form.update(cx, |form, cx| {
                form.saving = false;
                if saved {
                    form.step = next;
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let form = form.clone();
            let cancel = Button::new("recorded-name-delete-cancel")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let delete = Button::new("recorded-name-delete-confirm")
                .debug_selector(|| "recorded-name-delete-confirm".into())
                .label(tr("common.delete"))
                .primary()
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    form.update(cx, |form, cx| form.write(None, window, cx));
                });
            alert
                .title(tr("profile_card.recording_delete"))
                .description(tr("profile_card.recording_delete_text"))
                .footer(DialogFooter::new().child(cancel).child(delete))
                .on_ok(|_, _, _| false)
        });
    }
}

/// Counts down as in Teams, which stops by itself at zero.
fn seconds_left(elapsed: Duration) -> u64 {
    LONGEST_NAME.saturating_sub(elapsed).as_secs_f32().ceil() as u64
}

impl Render for RecordedNameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Step::Done(recording) = &self.step {
            let recording = recording.clone();
            let play = Button::new("recorded-name-play")
                .debug_selector(|| "recorded-name-play".into())
                .ghost()
                .disabled(self.saving)
                .icon(IconName::Volume2)
                .aria_label(tr("profile_card.say_name"))
                .tooltip(tr("profile_card.say_name"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    (this.voice).update(cx, |voice, cx| voice.play(recording.clone(), cx))
                }));
            let app = self.app.read(cx);
            let progress = self.voice.read(cx).progress();
            let preview = card_preview(app, saved_pronouns(app), progress, Some(play));
            return v_flex()
                .id("recorded-name-form")
                .debug_selector(|| "recorded-name-form".into())
                .track_focus(&self.focus)
                .child(preview)
                .child(announcement(
                    "recorded-name-news",
                    tr("profile_card.card_updated"),
                ));
        }
        let round = |id: &'static str, label: &str| {
            Button::new(id)
                .debug_selector(move || id.into())
                .aria_label(tr(label))
                .tooltip(tr(label))
                .w(px(ROUND_BUTTON))
                .h(px(ROUND_BUTTON))
                .rounded(px(ROUND_BUTTON / 2.))
        };
        let play = |recording: &Arc<[u8]>, cx: &mut Context<Self>| {
            let recording = recording.clone();
            round("recorded-name-play", "profile_card.say_name")
                .primary()
                .child(Icon::new(IconName::Play).size(px(ROUND_ICON)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    (this.voice).update(cx, |voice, cx| voice.play(recording.clone(), cx))
                }))
        };
        let (main, below) = match &self.step {
            Step::Done(_) => unreachable!("drawn above"),
            Step::Start | Step::Ending => (
                round("recorded-name-start", "profile_card.recording_start")
                    .danger()
                    .child(Icon::new(IconName::Mic).size(px(ROUND_ICON)))
                    .disabled(self.saving || matches!(self.step, Step::Ending))
                    .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                None,
            ),
            Step::Recording(recording, _) => (
                round("recorded-name-stop", "profile_card.recording_stop")
                    .danger()
                    .child(Icon::new(IconName::Square).size(px(ROUND_ICON)))
                    .on_click(cx.listener(|this, _, window, cx| this.stop(window, cx))),
                Some(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(seconds_left(recording.elapsed()).to_string())
                        .into_any_element(),
                ),
            ),
            Step::Recorded(recording) => (
                play(recording, cx),
                Some(
                    Button::new("recorded-name-again")
                        .debug_selector(|| "recorded-name-again".into())
                        .link()
                        .label(tr("profile_card.recording_again"))
                        .disabled(self.saving)
                        .on_click(cx.listener(|this, _, window, cx| this.start(window, cx)))
                        .into_any_element(),
                ),
            ),
            Step::Saved(recording) => (
                play(recording, cx),
                Some(
                    Button::new("recorded-name-delete")
                        .debug_selector(|| "recorded-name-delete".into())
                        .link()
                        .label(tr("profile_card.recording_delete"))
                        .disabled(self.saving)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.confirm_delete(window, cx)),
                        )
                        .into_any_element(),
                ),
            ),
        };
        // The button that comes next tells where the recording stands.
        let news = match self.step {
            Step::Recording(..) => tr("profile_card.recording_stop"),
            Step::Recorded(_) => tr("profile_card.say_name"),
            _ => String::new(),
        };
        v_flex()
            .id("recorded-name-form")
            .debug_selector(|| "recorded-name-form".into())
            .track_focus(&self.focus)
            .child(announcement("recorded-name-news", news))
            .gap(px(GAP))
            .child(hint("profile_card.recording_hint"))
            .child(
                v_flex()
                    .h(px(RECORDER_HEIGHT))
                    .items_center()
                    .justify_center()
                    .gap(px(GAP))
                    .child(main)
                    .children(below),
            )
    }
}

pub(super) fn open_recorded_name_form(
    app: &Entity<AppState>,
    saved: Option<Arc<[u8]>>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = match saved {
        Some(_) => "profile_card.edit_recording",
        None => "profile_card.record_name",
    };
    let app = app.clone();
    let form = cx.new(|cx| RecordedNameForm::new(app, saved, cx));
    let focus = form.read(cx).focus.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit = form.clone();
        let shown = form.read(cx);
        if matches!(shown.step, Step::Done(_)) {
            let footer = saved_footer(shown.saving, move |window, cx| {
                submit.update(cx, |form, cx| form.write(None, window, cx))
            });
            return dialog
                .title(tr("profile_card.card_updated"))
                .w(px(DIALOG_WIDTH))
                .child(form.clone())
                .footer(footer);
        }
        let (cancelled, escaped) = (form.clone(), form.clone());
        let blocked = shown.saving || !matches!(shown.step, Step::Recorded(_));
        let footer = DialogFooter::new()
            .child(
                Button::new("recorded-name-cancel")
                    .debug_selector(|| "recorded-name-cancel".into())
                    .label(tr("common.cancel"))
                    .on_click(move |_, window, cx| {
                        if cancelled.update(cx, |form, cx| form.may_close(window, cx)) {
                            window.close_dialog(cx);
                        }
                    }),
            )
            .child(
                Button::new("recorded-name-save")
                    .debug_selector(|| "recorded-name-save".into())
                    .primary()
                    .label(tr("common.save"))
                    .disabled(blocked)
                    .on_click(move |_, window, cx| {
                        submit.update(cx, |form, cx| form.save(window, cx));
                    }),
            );
        dialog
            .title(tr(title))
            .w(px(DIALOG_WIDTH))
            // A click beside it must not lose what was recorded.
            .overlay_closable(false)
            .child(form.clone())
            .footer(footer)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, window, cx| {
                escaped.update(cx, |form, cx| form.may_close(window, cx))
            })
    });
    // The card gives the keyboard back to the page when it closes, after this.
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{is_too_long, seconds_left};

    #[test]
    fn a_name_has_ten_seconds() {
        let left = |millis| seconds_left(Duration::from_millis(millis));
        assert_eq!((left(0), left(9_100), left(11_000)), (10, 1, 0));
    }

    #[test]
    fn pronouns_end_where_teams_ends_them() {
        assert!(!is_too_long(&"a".repeat(60)));
        assert!(is_too_long(&"a".repeat(61)));
    }
}

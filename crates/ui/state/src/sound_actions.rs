use chatsvc::personal::PersonalCookieTransport;
use chatsvc::sound_settings::{PersonalSoundSettings, SoundSettings};
use gpui_kit::Context;

use crate::app_state::{AppEvent, AppState};
use crate::backend::ConnectionState;
use crate::runtime;

const ORGID_PREFIX: &str = "8:orgid:";

pub fn user_mri(user_id: &str) -> String {
    if user_id.starts_with("8:") {
        user_id.to_owned()
    } else {
        format!("{ORGID_PREFIX}{user_id}")
    }
}

impl AppState {
    pub fn refresh_sound_settings(&mut self, cx: &mut Context<Self>) {
        if (self.engine.is_some() || self.personal_session.is_some())
            && let Some(previous) = self.unsent_sounds_from.take()
            && let Some(updated) = self.account_sounds.clone()
        {
            self.save_sound_settings(previous, updated, cx);
            return;
        }
        let read = if let Some(engine) = self.engine.clone() {
            runtime::spawn(async move { engine.sound_settings().await })
        } else if let Some(session) = self.personal_session.clone() {
            let ringtones = crate::notify::settings::load(&self.store).sounds.ringtones;
            let settings_lock = self.personal_chat_settings_lock.clone();
            runtime::spawn(async move {
                let _guard = settings_lock.lock().await;
                PersonalSoundSettings::new(PersonalCookieTransport::new(&session))
                    .read(ringtones)
                    .await
                    .map_err(Into::into)
            })
        } else {
            return;
        };
        let shown_at_start = self.account_sounds.clone();
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let settings = match read.await {
                Ok(Ok(settings)) => settings,
                Ok(Err(error)) => {
                    log.record_debug(format!("sound settings not read: {error}"));
                    this.update(cx, |state, _| state.account_settings_failed = true)
                        .ok();
                    return;
                }
                Err(_) => return,
            };
            this.update(cx, |state, cx| {
                if state.account_sounds == shown_at_start {
                    state.apply_account_sounds(settings, cx);
                } else {
                    state.refresh_sound_settings(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn save_sound_settings(
        &mut self,
        previous: SoundSettings,
        updated: SoundSettings,
        cx: &mut Context<Self>,
    ) {
        if self.engine.is_none() && !self.mode.demo && !self.mode.read_only {
            self.save_sounds_without_work_account(previous, updated, cx);
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            self.apply_account_sounds(previous, cx);
            return;
        };
        let Some(engine) = engine_or_demo else {
            self.account_sounds = Some(updated);
            return;
        };
        let Some(user_mri) = self.directory.me.as_ref().map(|me| user_mri(&me.user_id)) else {
            self.apply_account_sounds(previous, cx);
            return;
        };
        self.account_sounds = Some(updated.clone());
        let restore = previous.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.sound_setting"),
            async move {
                engine
                    .save_sound_settings(&user_mri, &previous, &updated)
                    .await
            },
            move |state, cx| state.apply_account_sounds(restore, cx),
            |_, _| {},
            cx,
        );
    }

    /// On a personal account, or on this device only while nobody is signed in.
    fn save_sounds_without_work_account(
        &mut self,
        previous: SoundSettings,
        updated: SoundSettings,
        cx: &mut Context<Self>,
    ) {
        self.account_sounds = Some(updated.clone());
        let Some(session) = self.personal_session.clone() else {
            if self.connection != ConnectionState::LoginRequired {
                self.unsent_sounds_from.get_or_insert(previous);
            }
            return;
        };
        let restore = previous.clone();
        let written = updated.clone();
        let settings_lock = self.personal_chat_settings_lock.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.sound_setting"),
            async move {
                let _guard = settings_lock.lock().await;
                PersonalSoundSettings::new(PersonalCookieTransport::new(&session))
                    .write(&previous, &updated)
                    .await
                    .map_err(Into::into)
            },
            move |state, cx| {
                if state.account_sounds.as_ref() == Some(&written) {
                    state.apply_account_sounds(restore, cx);
                } else {
                    state.refresh_sound_settings(cx);
                }
            },
            |_, _| {},
            cx,
        );
    }

    fn apply_account_sounds(&mut self, settings: SoundSettings, cx: &mut Context<Self>) {
        self.account_sounds = Some(settings);
        cx.emit(AppEvent::SoundSettings);
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::sounds::AlertSound;
    use gpui_kit::{AppContext as _, TestAppContext};

    use super::*;

    #[gpui_kit::test]
    fn a_sound_chosen_before_the_connection_waits_for_it(cx: &mut TestAppContext) {
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Default::default()));
        let first = SoundSettings::default();
        let with = |sound| SoundSettings {
            notification_sound_type: sound,
            ..first.clone()
        };
        app.update(cx, |state, cx| {
            state.connection = ConnectionState::Connecting;
            state.save_sound_settings(first.clone(), with(AlertSound::Tap), cx);
            state.save_sound_settings(with(AlertSound::Tap), with(AlertSound::Ping), cx);
            state.refresh_sound_settings(cx);
            assert_eq!(state.account_sounds, Some(with(AlertSound::Ping)));
            assert_eq!(state.unsent_sounds_from, Some(first.clone()));

            state.unsent_sounds_from = None;
            state.connection = ConnectionState::LoginRequired;
            state.save_sound_settings(first.clone(), with(AlertSound::Tap), cx);
            assert_eq!(state.account_sounds, Some(with(AlertSound::Tap)));
            assert_eq!(state.unsent_sounds_from, None);
        });
    }

    #[test]
    fn the_ringtone_endpoint_gets_a_skype_mri() {
        assert_eq!(user_mri("f74e540a"), "8:orgid:f74e540a");
        assert_eq!(user_mri("8:orgid:f74e540a"), "8:orgid:f74e540a");
    }
}

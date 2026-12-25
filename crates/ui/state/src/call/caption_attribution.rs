use chatsvc::{RecordingPolicy, TranscriptMeetingSettings};
use gpui_kit::Context;

use crate::app_state::AppState;
use crate::runtime;

/// Synced Teams account setting for speaker attribution in live captions and transcripts
/// (`attributionSettings.enableSpeakerAttribution`), paired with the home call account's tenant
/// `meetingPolicy.speakerAttributionMode`.
///
/// Never defaults to a guessed boolean when either the tenant policy or the account value could
/// not be read, keeps the last confirmed server value while a write is in flight, and marks the
/// setting unavailable and re-reads from Teams if a write fails (since the server may have accepted
/// the update before the reply was lost), so a user never sees their name shown as hidden when it
/// is not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CaptionAttribution {
    #[default]
    Unknown,
    Loading,
    /// Confirmed by the tenant meeting policy: admin disabled `"UserOverride"`, so Teams hides
    /// the user toggle.
    LockedByPolicy,
    Known {
        identify_me: bool,
        saving: bool,
    },
    Unavailable,
}

impl AppState {
    /// Whether this account and confirmed tenant meeting policy expose the user-level speaker
    /// attribution setting (`meetingPolicy.speakerAttributionMode` allows `"UserOverride"`).
    pub fn can_configure_caption_attribution(&self) -> bool {
        self.mode.capabilities().teams_and_channels
            && self.caption_attribution != CaptionAttribution::LockedByPolicy
    }

    pub fn refresh_caption_attribution(&mut self, cx: &mut Context<Self>) {
        if !self.mode.capabilities().teams_and_channels || self.mode.demo {
            return;
        }
        if matches!(
            self.caption_attribution,
            CaptionAttribution::Loading | CaptionAttribution::Known { saving: true, .. }
        ) {
            return;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            return;
        };
        self.caption_attribution_generation = self.caption_attribution_generation.wrapping_add(1);
        let generation = self.caption_attribution_generation;
        self.caption_attribution = CaptionAttribution::Loading;
        cx.notify();
        let read = runtime::spawn(async move { launcher.caption_attribution().await });
        cx.spawn(async move |this, cx| {
            let outcome = read.await;
            this.update(cx, |state, cx| {
                let result = match outcome {
                    Ok(result) => result,
                    Err(error) => Err(error.to_string()),
                };
                state.finish_caption_attribution_read(generation, result, cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn set_caption_attribution(&mut self, identify_me: bool, cx: &mut Context<Self>) {
        if self.mode.read_only || !self.can_configure_caption_attribution() {
            return;
        }
        if self.mode.demo {
            if self.caption_attribution
                != (CaptionAttribution::Known {
                    identify_me,
                    saving: false,
                })
            {
                self.caption_attribution = CaptionAttribution::Known {
                    identify_me,
                    saving: false,
                };
                cx.notify();
            }
            return;
        }
        let CaptionAttribution::Known {
            identify_me: previous,
            saving: false,
        } = self.caption_attribution
        else {
            return;
        };
        if previous == identify_me {
            return;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            return;
        };
        self.caption_attribution_generation = self.caption_attribution_generation.wrapping_add(1);
        let generation = self.caption_attribution_generation;
        // Keep the last confirmed account value displayed while saving so the UI never displays
        // an unconfirmed "hidden" state before Teams accepts the update.
        self.caption_attribution = CaptionAttribution::Known {
            identify_me: previous,
            saving: true,
        };
        cx.notify();
        let write =
            runtime::spawn(async move { launcher.save_caption_attribution(identify_me).await });
        cx.spawn(async move |this, cx| {
            let outcome = write.await;
            this.update(cx, |state, cx| {
                let result = match outcome {
                    Ok(result) => result,
                    Err(error) => Err(error.to_string()),
                };
                state.finish_caption_attribution_write(generation, identify_me, result, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_caption_attribution_read(
        &mut self,
        generation: u64,
        result: Result<(RecordingPolicy, TranscriptMeetingSettings), String>,
        cx: &mut Context<Self>,
    ) {
        if self.caption_attribution_generation != generation {
            return;
        }
        match result {
            Ok((policy, settings)) => {
                if !policy.speaker_attribution_user_override {
                    self.caption_attribution = CaptionAttribution::LockedByPolicy;
                } else {
                    let identify_me = settings
                        .enable_speaker_attribution
                        .unwrap_or(policy.speaker_attribution_default);
                    self.caption_attribution = CaptionAttribution::Known {
                        identify_me,
                        saving: false,
                    };
                }
            }
            Err(error) => {
                crate::diagnostics::record(format!(
                    "calls: caption attribution read failed: {error}"
                ));
                self.caption_attribution = CaptionAttribution::Unavailable;
            }
        }
        cx.notify();
    }

    fn finish_caption_attribution_write(
        &mut self,
        generation: u64,
        identify_me: bool,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        if self.caption_attribution_generation != generation {
            return;
        }
        match result {
            Ok(()) => {
                self.caption_attribution = CaptionAttribution::Known {
                    identify_me,
                    saving: false,
                };
                cx.notify();
            }
            Err(error) => {
                crate::diagnostics::record(format!(
                    "calls: caption attribution save failed: {error}"
                ));
                // The server may have accepted the save even though the reply timed out or was
                // lost; never restore the previous value as confirmed (especially if it was
                // hidden). Mark unavailable and re-read the true account + policy state.
                self.caption_attribution = CaptionAttribution::Unavailable;
                self.raise_notice(
                    app_base::ui_locale::tr("calls.notice.caption_attribution_save_failed"),
                    None,
                    cx,
                );
                self.refresh_caption_attribution(cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use super::*;
    use crate::app_state::Mode;

    #[gpui_kit::test]
    fn non_demo_starts_unknown_and_never_guesses_a_default_when_unreadable(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));

        app.update(cx, |state, cx| {
            assert_eq!(state.caption_attribution, CaptionAttribution::Unknown);
            // Toggling before a read succeeds must do nothing.
            state.set_caption_attribution(false, cx);
            assert_eq!(state.caption_attribution, CaptionAttribution::Unknown);

            // A failed policy or setting read marks the setting unavailable instead of falling
            // back to a default.
            let generation = state.caption_attribution_generation;
            state.finish_caption_attribution_read(generation, Err("policy unread".into()), cx);
            assert_eq!(state.caption_attribution, CaptionAttribution::Unavailable);

            // Toggling while unavailable is still ignored.
            state.set_caption_attribution(false, cx);
            assert_eq!(state.caption_attribution, CaptionAttribution::Unavailable);

            // A confirmed policy + account value populates Known.
            state.finish_caption_attribution_read(
                generation,
                Ok((
                    RecordingPolicy::default(),
                    TranscriptMeetingSettings {
                        enable_speaker_attribution: Some(false),
                    },
                )),
                cx,
            );
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::Known {
                    identify_me: false,
                    saving: false,
                }
            );

            // A later failed refresh clears the displayed value to Unavailable so a stale
            // "hidden" state is never shown if the account or policy could not be read.
            state.finish_caption_attribution_read(generation, Err("network".into()), cx);
            assert_eq!(state.caption_attribution, CaptionAttribution::Unavailable);
        });
    }

    #[gpui_kit::test]
    fn confirmed_tenant_policy_controls_unset_default_and_locked_visibility(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));

        app.update(cx, |state, cx| {
            let generation = state.caption_attribution_generation;
            let disabled_override = RecordingPolicy {
                speaker_attribution_user_override: true,
                speaker_attribution_default: false,
                ..RecordingPolicy::default()
            };
            state.finish_caption_attribution_read(
                generation,
                Ok((
                    disabled_override,
                    TranscriptMeetingSettings {
                        enable_speaker_attribution: None,
                    },
                )),
                cx,
            );
            assert!(state.can_configure_caption_attribution());
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::Known {
                    identify_me: false,
                    saving: false,
                }
            );

            // When the confirmed tenant policy forbids user override, the setting transitions to
            // LockedByPolicy (hiding the toggle and blocking writes).
            let locked_policy = RecordingPolicy {
                speaker_attribution_user_override: false,
                speaker_attribution_default: true,
                ..RecordingPolicy::default()
            };
            state.finish_caption_attribution_read(
                generation,
                Ok((
                    locked_policy,
                    TranscriptMeetingSettings {
                        enable_speaker_attribution: Some(false),
                    },
                )),
                cx,
            );
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::LockedByPolicy
            );
            assert!(!state.can_configure_caption_attribution());
            state.set_caption_attribution(true, cx);
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::LockedByPolicy
            );
        });
    }

    #[gpui_kit::test]
    fn write_failure_marks_unavailable_instead_of_restoring_previous_value(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));

        app.update(cx, |state, cx| {
            state.caption_attribution_generation = 4;
            state.caption_attribution = CaptionAttribution::Known {
                identify_me: false,
                saving: true,
            };

            // Stale read and stale write replies from earlier generations are ignored.
            state.finish_caption_attribution_read(
                3,
                Ok((
                    RecordingPolicy::default(),
                    TranscriptMeetingSettings {
                        enable_speaker_attribution: Some(true),
                    },
                )),
                cx,
            );
            state.finish_caption_attribution_write(3, true, Ok(()), cx);
            state.finish_caption_attribution_write(3, true, Err("stale".into()), cx);
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::Known {
                    identify_me: false,
                    saving: true,
                }
            );
            assert!(state.notice.is_none());

            // Failed save (e.g. reply lost after Teams accepted identify_me=true) must not restore
            // the previous hidden value as confirmed; it marks Unavailable and surfaces a notice.
            state.finish_caption_attribution_write(4, true, Err("timeout".into()), cx);
            assert_eq!(state.caption_attribution, CaptionAttribution::Unavailable);
            assert!(state.notice.is_some());

            // A subsequent confirmed read restores the authoritative server value.
            let generation = state.caption_attribution_generation;
            state.finish_caption_attribution_read(
                generation,
                Ok((
                    RecordingPolicy::default(),
                    TranscriptMeetingSettings {
                        enable_speaker_attribution: Some(true),
                    },
                )),
                cx,
            );
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::Known {
                    identify_me: true,
                    saving: false,
                }
            );

            // Confirmed save updates directly to the new value.
            state.caption_attribution_generation = 9;
            state.caption_attribution = CaptionAttribution::Known {
                identify_me: true,
                saving: true,
            };
            state.finish_caption_attribution_write(9, false, Ok(()), cx);
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::Known {
                    identify_me: false,
                    saving: false,
                }
            );
        });
    }

    #[gpui_kit::test]
    fn demo_read_only_and_personal_account_gating(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| {
            AppState::new(
                store,
                Mode {
                    demo: true,
                    ..Mode::default()
                },
            )
        });
        app.update(cx, |state, cx| {
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::Known {
                    identify_me: true,
                    saving: false,
                }
            );
            state.set_caption_attribution(false, cx);
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::Known {
                    identify_me: false,
                    saving: false,
                }
            );

            // Read-only mode blocks writes.
            state.mode.read_only = true;
            state.set_caption_attribution(true, cx);
            assert_eq!(
                state.caption_attribution,
                CaptionAttribution::Known {
                    identify_me: false,
                    saving: false,
                }
            );
        });

        // Personal accounts do not expose work transcript settings even in demo mode.
        let personal_store = Arc::new(Store::open_in_memory().unwrap());
        let personal = cx.new(|_| {
            AppState::new(
                personal_store,
                Mode {
                    demo: true,
                    context: crate::account_context::TeamsContext::Personal,
                    ..Mode::default()
                },
            )
        });
        personal.update(cx, |state, cx| {
            assert!(!state.can_configure_caption_attribution());
            assert_eq!(state.caption_attribution, CaptionAttribution::Unknown);
            state.set_caption_attribution(false, cx);
            assert_eq!(state.caption_attribution, CaptionAttribution::Unknown);
        });
    }
}

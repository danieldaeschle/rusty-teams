use agents::AgentProfile;
use gpui_kit::{App, Context};

use super::super::provider_keys;
use super::{AgentRuns, run_store};
use crate::runtime;

/// The settings change with every character that is typed.
const TYPING_PAUSE: std::time::Duration = std::time::Duration::from_secs(1);

struct Move {
    agent_id: String,
    key_id: String,
    key: String,
}

impl AgentRuns {
    pub(super) fn note_changed_keys(&mut self, before: &[AgentProfile]) {
        for agent in &self.settings.agents {
            let old = before.iter().find(|old| old.id == agent.id);
            if !agent.api_key().is_empty() && old.is_none_or(|old| old.api_key() != agent.api_key())
            {
                self.new_keys.insert(agent.id.clone());
            }
        }
        let gone = before.iter().filter(|old| {
            let mut agents = self.settings.agents.iter();
            !old.key_id.is_empty() && !agents.any(|agent| agent.key_id == old.key_id)
        });
        forget(gone.map(|old| old.key_id.clone()).collect());
    }

    /// A key that was just typed is left out until the keyring has answered.
    pub(super) fn save_settings(&self, cx: &App) {
        let mut settings = self.settings.clone();
        for agent in &mut settings.agents {
            if self.new_keys.contains(&agent.id) {
                agent.set_api_key(String::new());
            }
        }
        run_store::save_settings(&self.app.read(cx).store, &settings);
    }

    /// The app quits before the keyring has answered: the next start moves these keys.
    pub(super) fn keep_new_keys(&mut self, cx: &App) {
        if !self.new_keys.is_empty() {
            self.new_keys.clear();
            self.save_settings(cx);
        }
    }

    /// Moves every key that is still in the settings to the keyring, also those of versions that
    /// kept them in the database.
    pub(super) fn move_keys(&mut self, cx: &mut Context<Self>) {
        if self.moving_keys || self.app.read(cx).mode.demo || self.keys_to_move().is_empty() {
            return;
        }
        self.moving_keys = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TYPING_PAUSE).await;
                let Ok(moves) = this.update(cx, |runs, _| runs.keys_to_move()) else {
                    return;
                };
                let saved = runtime::spawn(async move {
                    tokio::task::spawn_blocking(move || {
                        moves
                            .into_iter()
                            .map(|entry| {
                                let saved = provider_keys::save(&entry.key_id, &entry.key);
                                (entry, saved)
                            })
                            .collect()
                    })
                    .await
                    .unwrap_or_default()
                })
                .await
                .unwrap_or_default();
                let more = this.update(cx, |runs, cx| runs.finish_moves(saved, cx));
                if !more.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    fn keys_to_move(&self) -> Vec<Move> {
        let agents = self.settings.agents.iter();
        agents
            .filter(|agent| !agent.api_key().is_empty())
            .map(|agent| Move {
                agent_id: agent.id.clone(),
                key_id: if agent.key_id.is_empty() {
                    uuid::Uuid::new_v4().to_string()
                } else {
                    agent.key_id.clone()
                },
                key: agent.api_key().to_owned(),
            })
            .collect()
    }

    /// True when a key was typed in the meantime.
    fn finish_moves(
        &mut self,
        moves: Vec<(Move, Result<(), String>)>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut refused = moves.is_empty();
        for (entry, saved) in moves {
            let mut agents = self.settings.agents.iter_mut();
            let agent = agents.find(|agent| agent.id == entry.agent_id);
            match (agent, saved) {
                (Some(agent), Ok(())) => {
                    agent.key_id = entry.key_id;
                    if agent.api_key() == entry.key {
                        agent.set_api_key(String::new());
                        self.new_keys.remove(&entry.agent_id);
                    }
                }
                (None, Ok(())) => forget(vec![entry.key_id]),
                (_, Err(error)) => {
                    log::warn!(
                        "no keyring, the key of an AI provider stays in the database: {error}"
                    );
                    self.new_keys.remove(&entry.agent_id);
                    refused = true;
                }
            }
        }
        self.save_settings(cx);
        cx.notify();
        self.moving_keys = !refused && !self.keys_to_move().is_empty();
        self.moving_keys
    }
}

fn forget(key_ids: Vec<String>) {
    if key_ids.is_empty() {
        return;
    }
    runtime::handle().spawn_blocking(move || {
        for key_id in key_ids {
            if let Err(error) = provider_keys::delete(&key_id) {
                log::warn!("the key of an AI provider stays in the keyring: {error}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agents::AgentSettings;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use super::*;
    use crate::agents::provider_keys::{REFUSED_KEY, with_api_key};
    use crate::app_state::{AppState, Mode};

    fn runs_with(cx: &mut TestAppContext, key: &str) -> (Arc<Store>, Entity<AgentRuns>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut settings = AgentSettings::default();
        let mut agent = AgentProfile::anthropic();
        agent.set_api_key(key.to_owned());
        settings.agents = vec![agent];
        run_store::save_settings(&store, &settings);
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        (store, cx.new(|cx| AgentRuns::new(app, cx)))
    }

    fn settle(cx: &mut TestAppContext, runs: &Entity<AgentRuns>) {
        for _ in 0..500 {
            cx.executor().advance_clock(TYPING_PAUSE);
            cx.run_until_parked();
            if !runs.read_with(cx, |runs, _| runs.moving_keys) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the keys are still on the way");
    }

    fn stored(store: &Store) -> AgentProfile {
        run_store::load_settings(store).agents.remove(0)
    }

    fn type_key(cx: &mut TestAppContext, runs: &Entity<AgentRuns>, key: &str) {
        runs.update(cx, |runs, cx| {
            runs.update_settings(
                |settings| settings.agents[0].set_api_key(key.to_owned()),
                cx,
            )
        });
    }

    fn key_of(profile: AgentProfile) -> Option<String> {
        let found = runtime::handle().block_on(with_api_key(profile));
        found.ok().map(|profile| profile.api_key().to_owned())
    }

    #[gpui_kit::test]
    fn a_key_from_the_database_moves_to_the_keyring(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (store, runs) = runs_with(cx, "old-key");
        settle(cx, &runs);
        let agent = stored(&store);
        assert_eq!(agent.api_key(), "");
        assert!(!agent.key_id.is_empty());
        assert_eq!(key_of(agent).as_deref(), Some("old-key"));
    }

    #[gpui_kit::test]
    fn a_typed_key_never_gets_into_the_database(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (store, runs) = runs_with(cx, "");
        type_key(cx, &runs, "first");
        assert_eq!(stored(&store).api_key(), "");
        settle(cx, &runs);
        let first = stored(&store);
        type_key(cx, &runs, "second");
        settle(cx, &runs);
        let second = stored(&store);
        assert_eq!(second.key_id, first.key_id);
        assert_eq!(second.api_key(), "");
        assert_eq!(key_of(second.clone()).as_deref(), Some("second"));

        runs.update(cx, |runs, cx| {
            runs.update_settings(|settings| settings.agents.clear(), cx)
        });
        for _ in 0..500 {
            if key_of(second.clone()).is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the key of a deleted agent is still in the keyring");
    }

    #[gpui_kit::test]
    fn a_key_typed_right_before_the_quit_is_kept(cx: &mut TestAppContext) {
        let (store, runs) = runs_with(cx, "");
        type_key(cx, &runs, "typed");
        assert_eq!(stored(&store).api_key(), "");
        runs.update(cx, |runs, cx| runs.keep_new_keys(cx));
        assert_eq!(stored(&store).api_key(), "typed");
    }

    #[gpui_kit::test]
    fn without_a_keyring_the_database_keeps_the_key(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (store, runs) = runs_with(cx, "");
        type_key(cx, &runs, REFUSED_KEY);
        settle(cx, &runs);
        let agent = stored(&store);
        assert_eq!((agent.api_key(), agent.key_id.as_str()), (REFUSED_KEY, ""));
    }
}

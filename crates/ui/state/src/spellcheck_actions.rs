use std::sync::Arc;

use gpui_kit::*;

use crate::app_state::{AppEvent, AppState};
use crate::runtime;
use crate::spellcheck::{self, Speller};

impl AppState {
    pub fn load_spellcheck_settings(&mut self) {
        let os_tag = app_base::ui_locale::os_language_tag();
        let ui_locale =
            app_base::ui_locale::effective_locale(app_base::ui_locale::load(&self.store));
        let state = &mut self.spellcheck;
        state.enabled = spellcheck::load_enabled(&self.store);
        state.languages = spellcheck::load_languages(&self.store, &[&os_tag, ui_locale]);
        state.own_words = spellcheck::load_own_words(&self.store);
    }

    /// Another org may have changed the shared settings meanwhile. Also needed before each change,
    /// so that saving doesn't undo theirs.
    pub(crate) fn reload_spellcheck_settings(&mut self, cx: &mut Context<Self>) {
        let state = &self.spellcheck;
        let (enabled, languages, own_words) = (
            state.enabled,
            state.languages.clone(),
            state.own_words.clone(),
        );
        self.load_spellcheck_settings();
        let same_languages = self.spellcheck.languages == languages;
        if same_languages
            && self.spellcheck.enabled == enabled
            && self.spellcheck.own_words == own_words
        {
            return;
        }
        if !same_languages {
            self.forget_speller();
        }
        self.ensure_speller(cx);
        cx.emit(AppEvent::Spellcheck);
        cx.notify();
    }

    fn forget_speller(&mut self) {
        self.spellcheck.speller = None;
        self.spellcheck.loading = false;
        self.spellcheck.generation += 1;
    }

    pub fn ensure_speller(&mut self, cx: &mut Context<Self>) {
        if self.spellcheck.enabled && self.spellcheck.speller.is_none() && !self.spellcheck.loading
        {
            self.reload_speller(cx);
        }
    }

    fn reload_speller(&mut self, cx: &mut Context<Self>) {
        self.spellcheck.loading = true;
        self.spellcheck.generation += 1;
        let generation = self.spellcheck.generation;
        let languages = self.spellcheck.languages.clone();
        let log = self.diagnostics.clone();
        let loading = cx.background_spawn(async move {
            let dictionaries = languages
                .iter()
                .filter_map(|code| spellcheck::find(code))
                .filter_map(|language| {
                    let files = spellcheck::locate(language)?;
                    spellcheck::load(&files)
                        .map_err(|error| {
                            log.record_debug(format!(
                                "spell check dictionary {} failed: {error}",
                                language.code
                            ))
                        })
                        .ok()
                })
                .collect();
            Speller::new(dictionaries)
        });
        cx.spawn(async move |this, cx| {
            let speller = loading.await;
            this.update(cx, |state, cx| {
                if state.spellcheck.generation != generation {
                    return;
                }
                state.spellcheck.loading = false;
                state.spellcheck.speller = Some(Arc::new(speller));
                cx.emit(AppEvent::Spellcheck);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn set_spellcheck_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.spellcheck.enabled = enabled;
        spellcheck::save_enabled(&self.store, enabled);
        if enabled {
            self.ensure_speller(cx);
        }
        cx.emit(AppEvent::Spellcheck);
        cx.notify();
    }

    pub fn add_spellcheck_language(&mut self, code: &str, cx: &mut Context<Self>) {
        let Some(language) = spellcheck::find(code) else {
            return;
        };
        self.reload_spellcheck_settings(cx);
        self.spellcheck.failed.remove(code);
        if self.spellcheck.languages.iter().any(|known| known == code) {
            return;
        }
        if spellcheck::locate(language).is_some() || self.mode.demo {
            self.spellcheck.languages.push(code.to_owned());
            spellcheck::save_languages(&self.store, &self.spellcheck.languages);
            self.reload_speller(cx);
            cx.notify();
            return;
        }
        self.spellcheck.downloading.insert(code.to_owned());
        let code = code.to_owned();
        cx.notify();
        let receiver = runtime::spawn(spellcheck::download(language));
        cx.spawn(async move |this, cx| {
            let outcome = receiver
                .await
                .unwrap_or_else(|_| Err("download stopped".to_owned()));
            this.update(cx, |state, cx| {
                state.spellcheck.downloading.remove(&code);
                state.reload_spellcheck_settings(cx);
                match outcome {
                    Ok(_) => {
                        if !state.spellcheck.languages.contains(&code) {
                            state.spellcheck.languages.push(code.clone());
                        }
                        spellcheck::save_languages(&state.store, &state.spellcheck.languages);
                        state.reload_speller(cx);
                    }
                    Err(error) => {
                        state
                            .diagnostics
                            .record_debug(format!("spell check download {code} failed: {error}"));
                        state.spellcheck.failed.insert(code.clone());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn remove_spellcheck_language(&mut self, code: &str, cx: &mut Context<Self>) {
        self.reload_spellcheck_settings(cx);
        self.spellcheck.languages.retain(|known| known != code);
        self.spellcheck.failed.remove(code);
        spellcheck::save_languages(&self.store, &self.spellcheck.languages);
        self.reload_speller(cx);
        cx.notify();
    }

    pub fn add_spellcheck_word(&mut self, word: &str, cx: &mut Context<Self>) {
        self.reload_spellcheck_settings(cx);
        if word.is_empty() || !self.spellcheck.own_words.insert(word.to_lowercase()) {
            return;
        }
        spellcheck::save_own_words(&self.store, &self.spellcheck.own_words);
        cx.emit(AppEvent::Spellcheck);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use crate::app_state::{AppEvent, AppState, Mode};

    fn home_and_guest(cx: &mut TestAppContext) -> (Entity<AppState>, Entity<AppState>) {
        cx.update(gpui_kit::init);
        let home_store = Arc::new(Store::open_in_memory().unwrap());
        home_store
            .set_meta("spellcheck.languages", "en-US")
            .unwrap();
        let guest_store = Arc::new(Store::open_in_memory().unwrap());
        guest_store.take_app_settings_from(home_store.clone());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        (
            cx.new(|_| AppState::new(home_store, mode)),
            cx.new(|_| AppState::new(guest_store, mode)),
        )
    }

    #[gpui_kit::test]
    fn another_org_picks_up_the_spell_check_settings_when_it_shows(cx: &mut TestAppContext) {
        let (home, guest) = home_and_guest(cx);
        home.update(cx, |state, cx| state.ensure_speller(cx));
        guest.update(cx, |state, cx| {
            state.add_spellcheck_language("de", cx);
            state.add_spellcheck_word("Fabrikam", cx);
        });
        cx.run_until_parked();
        let mut changes = cx.events::<AppEvent, _>(&home);
        home.update(cx, |state, cx| {
            let before = state.spellcheck.generation;
            state.set_shown(true, cx);
            assert!(state.spellcheck.languages.contains(&"de".to_owned()));
            assert!(state.spellcheck.own_words.contains("fabrikam"));
            assert!(state.spellcheck.generation > before, "other dictionaries");
        });
        assert!(matches!(changes.try_recv(), Ok(AppEvent::Spellcheck)));
        cx.run_until_parked();
        assert!(home.read_with(cx, |state, _| state.spellcheck.speller.is_some()));

        while changes.try_recv().is_ok() {}
        home.update(cx, |state, cx| state.set_shown(true, cx));
        assert!(
            !std::iter::from_fn(|| changes.try_recv().ok())
                .any(|event| matches!(event, AppEvent::Spellcheck)),
            "nothing changed meanwhile"
        );
    }

    /// A chat of the hidden org can still be open in a window of its own.
    #[gpui_kit::test]
    fn a_change_in_a_hidden_org_keeps_what_the_shown_one_changed(cx: &mut TestAppContext) {
        type Change = fn(&mut AppState, &mut gpui_kit::Context<AppState>);
        let changes: [(Change, &[&str], &[&str]); 3] = [
            (
                |state, cx| state.add_spellcheck_word("Contoso", cx),
                &["en-US", "de"],
                &["contoso", "fabrikam"],
            ),
            (
                |state, cx| state.add_spellcheck_language("fr", cx),
                &["en-US", "de", "fr"],
                &["fabrikam"],
            ),
            (
                |state, cx| state.remove_spellcheck_language("en-US", cx),
                &["de"],
                &["fabrikam"],
            ),
        ];
        for (change, languages, words) in changes {
            let (home, guest) = home_and_guest(cx);
            guest.update(cx, |state, cx| {
                state.add_spellcheck_word("Fabrikam", cx);
                state.add_spellcheck_language("de", cx);
            });
            home.update(cx, change);
            guest.update(cx, |state, cx| {
                state.set_shown(true, cx);
                assert_eq!(state.spellcheck.languages, languages);
                let mut own_words: Vec<_> = state.spellcheck.own_words.iter().collect();
                own_words.sort_unstable();
                assert_eq!(own_words, words);
            });
        }
    }

    #[gpui_kit::test]
    fn spell_check_turned_off_in_one_org_is_off_in_the_other(cx: &mut TestAppContext) {
        let (home, guest) = home_and_guest(cx);
        for enabled in [false, true] {
            guest.update(cx, |state, cx| state.set_spellcheck_enabled(enabled, cx));
            home.update(cx, |state, cx| {
                state.set_shown(true, cx);
                assert_eq!(state.spellcheck.enabled, enabled);
            });
        }
    }
}

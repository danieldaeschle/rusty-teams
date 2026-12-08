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

    pub fn ensure_speller(&mut self, cx: &mut Context<Self>) {
        if self.spellcheck.enabled && self.spellcheck.speller.is_none() && !self.spellcheck.loading
        {
            self.reload_speller(cx);
        }
    }

    fn reload_speller(&mut self, cx: &mut Context<Self>) {
        if !self.mode.demo {
            let missing: Vec<String> = self
                .spellcheck
                .languages
                .iter()
                .filter(|code| {
                    !self.spellcheck.downloading.contains(*code)
                        && !self.spellcheck.failed.contains(*code)
                        && spellcheck::find(code)
                            .is_some_and(|language| spellcheck::locate(language).is_none())
                })
                .cloned()
                .collect();
            for code in missing {
                self.download_spellcheck_language(code, cx);
            }
        }
        self.spellcheck.loading = true;
        self.spellcheck.generation += 1;
        let generation = self.spellcheck.generation;
        let languages = self.spellcheck.languages.clone();
        let loading = cx.background_spawn(async move {
            let dictionaries = languages
                .iter()
                .filter_map(|code| spellcheck::find(code))
                .filter_map(|language| {
                    let files = spellcheck::locate(language)?;
                    spellcheck::load(&files)
                        .map_err(|error| {
                            log::warn!("spell check dictionary {} failed: {error}", language.code)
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
        if self.spellcheck.languages.iter().any(|known| known == code) {
            return;
        }
        self.spellcheck.failed.remove(code);
        if spellcheck::locate(language).is_some() || self.mode.demo {
            self.spellcheck.languages.push(code.to_owned());
            spellcheck::save_languages(&self.store, &self.spellcheck.languages);
            self.reload_speller(cx);
            cx.notify();
            return;
        }
        self.download_spellcheck_language(code.to_owned(), cx);
    }

    fn download_spellcheck_language(&mut self, code: String, cx: &mut Context<Self>) {
        let Some(language) = spellcheck::find(&code) else {
            return;
        };
        self.spellcheck.downloading.insert(code.clone());
        cx.notify();
        let receiver = runtime::spawn(spellcheck::download(language));
        cx.spawn(async move |this, cx| {
            let outcome = receiver
                .await
                .unwrap_or_else(|_| Err("download stopped".to_owned()));
            this.update(cx, |state, cx| {
                state.spellcheck.downloading.remove(&code);
                match outcome {
                    Ok(_) => {
                        if !state.spellcheck.languages.contains(&code) {
                            state.spellcheck.languages.push(code.clone());
                        }
                        spellcheck::save_languages(&state.store, &state.spellcheck.languages);
                        state.reload_speller(cx);
                    }
                    Err(error) => {
                        log::warn!("spell check download {code} failed: {error}");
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
        self.spellcheck.languages.retain(|known| known != code);
        self.spellcheck.failed.remove(code);
        spellcheck::save_languages(&self.store, &self.spellcheck.languages);
        self.reload_speller(cx);
        cx.notify();
    }

    pub fn add_spellcheck_word(&mut self, word: &str, cx: &mut Context<Self>) {
        if word.is_empty() || !self.spellcheck.own_words.insert(word.to_lowercase()) {
            return;
        }
        spellcheck::save_own_words(&self.store, &self.spellcheck.own_words);
        cx.emit(AppEvent::Spellcheck);
        cx.notify();
    }
}

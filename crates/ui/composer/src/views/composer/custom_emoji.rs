use super::*;

const PREFIX: &str = "custom-emoji:";

pub(super) fn key(token: &InlineToken) -> Option<&str> {
    token.id().strip_prefix(PREFIX)
}

pub(super) fn token(id: &str) -> InlineToken {
    InlineToken::new(format!("{PREFIX}{id}"), CUSTOM_EMOJI_MARK.to_string())
        .with_label(crate::rows::reaction_text(id))
}

impl Composer {
    pub(super) fn on_emoji_event(
        &mut self,
        _: &Entity<AppState>,
        event: &AppEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AppEvent::ChatSettings => self.follow_markdown_mode(window, cx),
            AppEvent::CustomEmoji => {
                // The first shortcut can be complete before the catalog arrives.
                if let Some(pending) = self.pending_shortcode.take()
                    && self.input.read(cx).selected_range() == (pending.end..pending.end)
                    && self.input.read(cx).value().as_ref() == self.draft.text()
                    && !self.draft.in_code(pending.start.saturating_sub(1))
                    && self.convert_custom_emoji(pending, window, cx)
                {
                    self.schedule_draft_save(cx);
                }
                self.update_emoji_matches(true, cx);
                cx.notify();
            }
            // Engine startup emits Status. A restored token may already exist
            // even though its image could not be requested at restore time.
            AppEvent::Status if self.app.read(cx).engine.is_some() => {
                self.request_emoji_images(self.draft.custom_emojis().map(|(_, key)| key), cx);
                self.request_glyph_pictures(cx);
            }
            AppEvent::Sidebar | AppEvent::Directory => self.follow_files_refusal(window, cx),
            AppEvent::AppCard { run, card } => self.receive_app_card(run, card, cx),
            AppEvent::Images(_)
                if self.app_picker.is_some()
                    || self.emoji_popup.is_some()
                    || self.shows_emoji_pictures(cx)
                    || self.draft.custom_emojis().next().is_some() =>
            {
                cx.notify()
            }
            _ => {}
        }
    }

    pub(super) fn convert_custom_emoji(
        &mut self,
        trailing: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((range, code)) = emoji::closing_code(self.draft.text(), trailing.start) else {
            return false;
        };
        let Some(key) = emoji::custom_key(code, &self.app.read(cx).custom_emoji).map(str::to_owned)
        else {
            self.pending_shortcode = self.app.read(cx).custom_emoji_loading().then_some(trailing);
            return false;
        };
        let before = self.draft.clone();
        let end = self.draft.replace_with_custom_emoji(range, &key);
        self.finish_conversion(before, end + trailing.len(), window, cx);
        if !trailing.is_empty() {
            // Backspace after a space should still delete the space.
            self.conversion = None;
        }
        self.remember_emoji(&key, cx);
        true
    }

    pub(super) fn request_emoji_images<'a>(
        &self,
        keys: impl Iterator<Item = &'a str>,
        cx: &mut Context<Self>,
    ) {
        let directory = &self.app.read(cx).directory;
        let mut seen = std::collections::HashSet::new();
        let images: Vec<_> = keys
            .filter_map(crate::rows::custom_emoji_image)
            .filter(|image| directory.image(&image.url).is_none() && seen.insert(image.url.clone()))
            .collect();
        if !images.is_empty() {
            self.app
                .update(cx, |state, cx| state.request_images(images, cx));
        }
    }

    pub(super) fn sync_custom_emoji(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mut added = Vec::new();
        for (range, id) in self.draft.custom_emojis() {
            let state = self.input.read(cx);
            if state
                .tokens()
                .iter()
                .any(|span| span.range() == range && key(span.token()) == Some(id))
            {
                continue;
            }
            let token = token(id);
            self.input.update(cx, |state, cx| {
                let selection = state.selected_range();
                if state
                    .replace_range_with_token(range, token, window, cx)
                    .is_ok()
                {
                    state.set_selected_range(selection, cx);
                    added.push(id);
                }
            });
        }
        self.request_emoji_images(added.into_iter(), cx);
    }
}

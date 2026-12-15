use super::*;

const PREFIX: &str = "custom-emoji:";

pub(super) fn key(token: &InlineToken) -> Option<&str> {
    token.id().strip_prefix(PREFIX)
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
            AppEvent::CustomEmoji => {
                // The first shortcut can be complete before the catalog arrives.
                if let Some(cursor) = self.pending_shortcode.take()
                    && self.input.read(cx).selected_range() == (cursor..cursor)
                    && self.convert_custom_emoji(cursor, window, cx)
                {
                    self.schedule_draft_save(cx);
                }
                self.emoji_popup = None;
                self.update_emoji(cx);
                cx.notify();
            }
            AppEvent::Images(_)
                if self.emoji_popup.is_some() || self.draft.custom_emojis().next().is_some() =>
            {
                cx.notify()
            }
            _ => {}
        }
    }

    pub(super) fn convert_custom_emoji(
        &mut self,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((range, code)) = emoji::closing_code(self.draft.text(), cursor) else {
            return false;
        };
        let Some(key) = self
            .app
            .read(cx)
            .custom_emoji
            .iter()
            .find(|key| {
                chatsvc::custom_emoji(key)
                    .is_some_and(|emoji| emoji.name.eq_ignore_ascii_case(code))
            })
            .cloned()
        else {
            self.pending_shortcode = self.app.read(cx).custom_emoji_loading().then_some(cursor);
            return false;
        };
        let before = self.draft.clone();
        let end = self.draft.replace_with_custom_emoji(range, &key);
        self.finish_conversion(before, end, window, cx);
        self.remember_emoji(&key, cx);
        true
    }

    pub(super) fn request_emoji_images<'a>(
        &self,
        keys: impl Iterator<Item = &'a str>,
        cx: &mut Context<Self>,
    ) {
        let directory = &self.app.read(cx).directory;
        let images: Vec<_> = keys
            .filter_map(crate::rows::custom_emoji_image)
            .filter(|image| directory.image(&image.url).is_none())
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
            let token = InlineToken::new(
                format!("{PREFIX}{id}"),
                self.draft.text()[range.clone()].to_owned(),
            )
            .with_label(crate::rows::reaction_text(id));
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

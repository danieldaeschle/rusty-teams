use gpui_kit::Context;

use crate::app_state::AppState;
use crate::emoticons;
use crate::rows::custom_emoji_image;

/// What the reaction bar shows for each saved id: a glyph, or the key itself for an org emoji.
pub fn quick_reaction_glyphs(reaction_ids: &[String], skin_tone: u8) -> Vec<String> {
    reaction_ids
        .iter()
        .filter_map(|reaction_id| {
            if chatsvc::custom_emoji(reaction_id).is_some() {
                return Some(reaction_id.clone());
            }
            let glyph = chatsvc::reaction_glyph_for_key(reaction_id)?;
            Some(emoticons::with_tone(&glyph, skin_tone))
        })
        .collect()
}

pub fn reaction_id_for_glyph(glyph: &str) -> Option<String> {
    chatsvc::reaction_key(&emoticons::without_tone(glyph))
}

pub fn slots_for(reaction_ids: &[String]) -> Vec<Option<String>> {
    let length = reaction_ids.len().max(teams_core::DEFAULT_REACTION_SLOTS);
    (0..length)
        .map(|index| reaction_ids.get(index).cloned())
        .collect()
}

/// Teams' replace rule: an id already in another slot leaves that slot empty.
pub fn place_in_slot(slots: &mut [Option<String>], index: usize, reaction_id: String) {
    for slot in slots.iter_mut() {
        if slot.as_deref() == Some(reaction_id.as_str()) {
            *slot = None;
        }
    }
    if let Some(slot) = slots.get_mut(index) {
        *slot = Some(reaction_id);
    }
}

pub fn filled(slots: &[Option<String>]) -> Vec<String> {
    slots.iter().flatten().cloned().collect()
}

impl AppState {
    pub fn default_reactions(&self) -> Vec<String> {
        teams_core::default_reactions(&self.store)
    }

    pub fn quick_reactions(&self) -> Vec<String> {
        quick_reaction_glyphs(
            &self.default_reactions(),
            teams_core::skin_tone(&self.store),
        )
    }

    /// Fetches the pictures of the org emoji among `reactions` that are not in yet.
    pub fn request_custom_emoji_images(&mut self, reactions: &[String], cx: &mut Context<Self>) {
        let missing: Vec<_> = reactions
            .iter()
            .filter(|reaction| chatsvc::custom_emoji(reaction).is_some())
            .filter_map(|reaction| custom_emoji_image(reaction))
            .filter(|image| self.directory.needs_image(&image.url))
            .collect();
        if !missing.is_empty() {
            self.request_images(missing, cx);
        }
    }

    pub fn set_default_reactions(&mut self, reaction_ids: Vec<String>, cx: &mut Context<Self>) {
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let previous = self.default_reactions();
        let _ = teams_core::store_account_default_reactions(&self.store, Some(&reaction_ids));
        self.changed(cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.default_reactions"),
            async move { engine.set_default_reactions(&reaction_ids).await },
            move |state, cx| {
                let _ = teams_core::store_account_default_reactions(&state.store, Some(&previous));
                state.changed(cx);
            },
            |_, _| {},
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn teams_defaults_show_as_glyphs_and_like_takes_the_tone() {
        let defaults = ids(&teams_core::TEAMS_DEFAULT_REACTIONS);
        assert_eq!(
            quick_reaction_glyphs(&defaults, 0),
            ["\u{1F44D}", "\u{2764}", "\u{1F606}", "\u{1F62E}"]
        );
        assert_eq!(quick_reaction_glyphs(&defaults, 2)[0], "\u{1F44D}\u{1F3FC}");
        assert_eq!(
            chatsvc::reaction_key(&quick_reaction_glyphs(&defaults, 2)[0]).as_deref(),
            Some("yes-tone2")
        );
    }

    #[test]
    fn quick_reaction_heart_draws_with_emoji_presentation() {
        let defaults = ids(&teams_core::TEAMS_DEFAULT_REACTIONS);
        let shown: Vec<String> = quick_reaction_glyphs(&defaults, 0)
            .iter()
            .map(|glyph| emoticons::emoji_presentation(glyph))
            .collect();
        assert_eq!(
            shown,
            ["\u{1F44D}", "\u{2764}\u{FE0F}", "\u{1F606}", "\u{1F62E}"]
        );
    }

    #[test]
    fn unknown_ids_are_left_out() {
        assert_eq!(
            quick_reaction_glyphs(&ids(&["heart", "custom-gone"]), 0),
            ["\u{2764}"]
        );
    }

    #[test]
    fn org_emoji_keep_their_key_in_the_bar_and_when_saved() {
        let custom = "team-party;0-demo-abc";
        assert_eq!(
            quick_reaction_glyphs(&ids(&["like", custom]), 2),
            ["\u{1F44D}\u{1F3FC}", custom]
        );
        assert_eq!(reaction_id_for_glyph(custom).as_deref(), Some(custom));
    }

    #[test]
    fn picked_glyphs_store_the_untoned_id() {
        assert_eq!(
            reaction_id_for_glyph("\u{1F44D}\u{1F3FC}").as_deref(),
            Some("like")
        );
        assert_eq!(
            reaction_id_for_glyph("\u{2764}\u{FE0F}").as_deref(),
            Some("heart")
        );
    }

    #[test]
    fn there_are_always_five_slots_and_a_repeat_moves() {
        let mut slots = slots_for(&ids(&["like", "heart"]));
        assert_eq!(slots.len(), 5);
        place_in_slot(&mut slots, 3, "like".to_owned());
        assert_eq!(filled(&slots), ["heart", "like"]);
        assert_eq!(slots[0], None);
        assert_eq!(slots_for(&ids(&["a", "b", "c", "d", "e", "f"])).len(), 6);
    }
}

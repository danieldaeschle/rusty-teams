use super::caption_style::{CaptionColors, CaptionHeight, CaptionPosition, CaptionSize};
use super::side_panel::SIDE_PANEL_WIDTH;

const LAYOUT_META_KEY: &str = "call_layout";
const HIDE_NO_VIDEO_META_KEY: &str = "call_hide_no_video";
const CHAT_BUBBLES_META_KEY: &str = "call_chat_bubbles";
const HIDE_TIMER_META_KEY: &str = "call_hide_timer";
const CAPTION_SIZE_META_KEY: &str = "call_caption_size";
const CAPTION_POSITION_META_KEY: &str = "call_caption_position";
const CAPTION_HEIGHT_META_KEY: &str = "call_caption_height";
const CAPTION_TEXT_COLOR_META_KEY: &str = "call_caption_text_color";
const CAPTION_BACKGROUND_META_KEY: &str = "call_caption_background";
const GALLERY_ON_TOP_META_KEY: &str = "call_gallery_on_top";
const SIDE_PANEL_WIDTH_META_KEY: &str = "call_side_panel_width";
const SHARE_AS_LIST_META_KEY: &str = "call_share_as_list";
const SHARE_PREVIEW_SMALL_META_KEY: &str = "call_share_preview_small";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallLayout {
    #[default]
    Gallery,
    Speaker,
    Content,
    /// Never saved: it belongs to one meeting.
    Together,
}

impl CallLayout {
    pub fn label(self) -> &'static str {
        match self {
            CallLayout::Gallery => crate::i18n::tr_static("calls.model.layout_gallery"),
            CallLayout::Speaker => crate::i18n::tr_static("calls.model.layout_speaker"),
            CallLayout::Content => crate::i18n::tr_static("calls.model.layout_content"),
            CallLayout::Together => crate::i18n::tr_static("calls.together.title"),
        }
    }

    fn meta(self) -> &'static str {
        match self {
            CallLayout::Gallery | CallLayout::Together => "gallery",
            CallLayout::Speaker => "speaker",
            CallLayout::Content => "content",
        }
    }

    fn from_meta(value: &str) -> CallLayout {
        match value {
            "speaker" => CallLayout::Speaker,
            "content" => CallLayout::Content,
            _ => CallLayout::Gallery,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewSettings {
    pub layout: CallLayout,
    pub layout_before_content: CallLayout,
    pub hide_no_video: bool,
    /// The people are above the shared content instead of right of it.
    pub gallery_on_top: bool,
    pub chat_bubbles: bool,
    pub hide_me: bool,
    pub hide_timer: bool,
    pub caption_size: CaptionSize,
    pub caption_position: CaptionPosition,
    pub caption_height: CaptionHeight,
    pub caption_colors: CaptionColors,
    /// Width the user dragged the side panels to, in whole pixels.
    pub side_panel_width: u32,
    /// The share panel lists the windows without pictures.
    pub share_as_list: bool,
    pub share_preview_small: bool,
}

impl Default for ViewSettings {
    fn default() -> Self {
        ViewSettings {
            layout: CallLayout::Gallery,
            layout_before_content: CallLayout::Gallery,
            hide_no_video: false,
            gallery_on_top: false,
            chat_bubbles: true,
            hide_me: false,
            hide_timer: false,
            caption_size: CaptionSize::Medium,
            caption_position: CaptionPosition::Bottom,
            caption_height: CaptionHeight::default(),
            caption_colors: CaptionColors::default(),
            side_panel_width: SIDE_PANEL_WIDTH as u32,
            share_as_list: false,
            share_preview_small: false,
        }
    }
}

impl ViewSettings {
    pub fn load(store: &store::Store) -> ViewSettings {
        let flag = |key: &str, default: bool| match store.meta(key).ok().flatten().as_deref() {
            Some("1") => true,
            Some("0") => false,
            _ => default,
        };
        let text = |key: &str| store.meta(key).ok().flatten();
        let layout = store
            .meta(LAYOUT_META_KEY)
            .ok()
            .flatten()
            .map_or(CallLayout::Gallery, |value| CallLayout::from_meta(&value));
        ViewSettings {
            layout,
            hide_no_video: flag(HIDE_NO_VIDEO_META_KEY, false),
            gallery_on_top: flag(GALLERY_ON_TOP_META_KEY, false),
            chat_bubbles: flag(CHAT_BUBBLES_META_KEY, true),
            hide_timer: flag(HIDE_TIMER_META_KEY, false),
            caption_size: store
                .meta(CAPTION_SIZE_META_KEY)
                .ok()
                .flatten()
                .map_or(CaptionSize::default(), |value| {
                    CaptionSize::from_meta(&value)
                }),
            caption_position: store
                .meta(CAPTION_POSITION_META_KEY)
                .ok()
                .flatten()
                .map_or(CaptionPosition::default(), |value| {
                    CaptionPosition::from_meta(&value)
                }),
            caption_height: text(CAPTION_HEIGHT_META_KEY)
                .map_or(CaptionHeight::default(), |value| {
                    CaptionHeight::from_meta(&value)
                }),
            caption_colors: CaptionColors::from_meta(
                text(CAPTION_TEXT_COLOR_META_KEY).as_deref(),
                text(CAPTION_BACKGROUND_META_KEY).as_deref(),
            ),
            side_panel_width: store
                .meta(SIDE_PANEL_WIDTH_META_KEY)
                .ok()
                .flatten()
                .and_then(|value| value.parse::<u32>().ok())
                .map_or(SIDE_PANEL_WIDTH as u32, |width| {
                    width.max(SIDE_PANEL_WIDTH as u32)
                }),
            share_as_list: flag(SHARE_AS_LIST_META_KEY, false),
            share_preview_small: flag(SHARE_PREVIEW_SMALL_META_KEY, false),
            ..ViewSettings::default()
        }
    }

    pub fn save(&self, store: &store::Store) {
        let _ = store.set_meta(LAYOUT_META_KEY, self.layout.meta());
        let _ = store.set_meta(
            HIDE_NO_VIDEO_META_KEY,
            if self.hide_no_video { "1" } else { "0" },
        );
        let _ = store.set_meta(
            CHAT_BUBBLES_META_KEY,
            if self.chat_bubbles { "1" } else { "0" },
        );
        let _ = store.set_meta(HIDE_TIMER_META_KEY, if self.hide_timer { "1" } else { "0" });
        let _ = store.set_meta(CAPTION_SIZE_META_KEY, self.caption_size.meta());
        let _ = store.set_meta(CAPTION_POSITION_META_KEY, self.caption_position.meta());
        let _ = store.set_meta(CAPTION_HEIGHT_META_KEY, self.caption_height.meta());
        let _ = store.set_meta(
            CAPTION_TEXT_COLOR_META_KEY,
            self.caption_colors.text().meta(),
        );
        let _ = store.set_meta(
            CAPTION_BACKGROUND_META_KEY,
            self.caption_colors.background().meta(),
        );
        let _ = store.set_meta(
            SIDE_PANEL_WIDTH_META_KEY,
            &self.side_panel_width.to_string(),
        );
        for (key, on) in [
            (GALLERY_ON_TOP_META_KEY, self.gallery_on_top),
            (SHARE_AS_LIST_META_KEY, self.share_as_list),
            (SHARE_PREVIEW_SMALL_META_KEY, self.share_preview_small),
        ] {
            let _ = store.set_meta(key, if on { "1" } else { "0" });
        }
    }

    pub fn choose(&mut self, layout: CallLayout) {
        if layout == CallLayout::Content && self.layout != CallLayout::Content {
            self.layout_before_content = self.layout;
        }
        self.layout = layout;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caption_style::CaptionColor;

    #[test]
    fn the_defaults_are_gallery_with_bubbles_on() {
        let store = store::Store::open_in_memory().unwrap();
        let settings = ViewSettings::load(&store);
        assert_eq!(settings.layout, CallLayout::Gallery);
        assert!(settings.chat_bubbles);
        assert!(!settings.hide_no_video);
        assert!(!settings.gallery_on_top);
        assert!(!settings.hide_me);
        assert!(!settings.hide_timer);
        assert_eq!(settings.caption_size, CaptionSize::Medium);
        assert_eq!(settings.caption_position, CaptionPosition::Bottom);
        assert_eq!(settings.caption_height, CaptionHeight::Medium);
        assert_eq!(settings.caption_colors.text(), CaptionColor::White);
        assert_eq!(settings.caption_colors.background(), CaptionColor::Black);
        assert_eq!(settings.side_panel_width, 320);
    }

    #[test]
    fn choices_survive_a_restart() {
        let store = store::Store::open_in_memory().unwrap();
        let mut settings = ViewSettings::load(&store);
        settings.choose(CallLayout::Speaker);
        settings.hide_no_video = true;
        settings.gallery_on_top = true;
        settings.chat_bubbles = false;
        settings.hide_me = true;
        settings.hide_timer = true;
        settings.caption_size = CaptionSize::Large;
        settings.caption_position = CaptionPosition::Top;
        settings.caption_height = CaptionHeight::Large;
        settings.caption_colors = CaptionColors::default()
            .with_text(CaptionColor::Yellow)
            .with_background(CaptionColor::Blue);
        settings.side_panel_width = 480;
        settings.share_as_list = true;
        settings.share_preview_small = true;
        settings.save(&store);
        let loaded = ViewSettings::load(&store);
        assert_eq!(loaded.layout, CallLayout::Speaker);
        assert!(loaded.hide_no_video);
        assert!(loaded.gallery_on_top);
        assert!(!loaded.chat_bubbles);
        assert!(!loaded.hide_me);
        assert!(loaded.hide_timer);
        assert_eq!(loaded.caption_size, CaptionSize::Large);
        assert_eq!(loaded.caption_position, CaptionPosition::Top);
        assert_eq!(loaded.caption_height, CaptionHeight::Large);
        assert_eq!(loaded.caption_colors, settings.caption_colors);
        assert_eq!(loaded.side_panel_width, 480);
    }

    #[test]
    fn a_stored_panel_width_below_the_default_or_unreadable_falls_back() {
        let store = store::Store::open_in_memory().unwrap();
        store.set_meta(SIDE_PANEL_WIDTH_META_KEY, "100").unwrap();
        assert_eq!(ViewSettings::load(&store).side_panel_width, 320);
        store.set_meta(SIDE_PANEL_WIDTH_META_KEY, "wide").unwrap();
        assert_eq!(ViewSettings::load(&store).side_panel_width, 320);
    }

    #[test]
    fn content_remembers_the_layout_to_fall_back_to() {
        let mut settings = ViewSettings::default();
        settings.choose(CallLayout::Speaker);
        settings.choose(CallLayout::Content);
        assert_eq!(settings.layout_before_content, CallLayout::Speaker);
        settings.choose(CallLayout::Content);
        assert_eq!(settings.layout_before_content, CallLayout::Speaker);
    }
}

use gpui_kit::*;

use super::image_memory::bounded;
use crate::data::{Directory, section_icon};
use crate::emoticons::picture;
use crate::rows::custom_emoji_image;
use crate::theme;

pub(super) const ORG_EMOJI_TAG: &str = "section-org-emoji";

/// The icon of a chat section: a Teams emoji, or the picture of an org emoji. An org emoji keeps
/// its place while its picture loads. `None` without an icon that can be drawn.
pub(super) fn section_icon_picture(
    emoji: Option<&str>,
    size: f32,
    directory: &Directory,
) -> Option<AnyElement> {
    let key = emoji?;
    if chatsvc::custom_emoji(key).is_some() {
        return org_emoji_picture(key, size, directory);
    }
    let glyph = section_icon(Some(key))?;
    Some(
        div()
            .flex_none()
            .text_size(px(size))
            .font_family(theme::EMOJI_FONT_FAMILY)
            .child(picture(glyph, size))
            .into_any_element(),
    )
}

/// The first frame only: the image has no element id, so it does not play. A playing one would
/// draw the whole chat list again for every frame of the display.
fn org_emoji_picture(key: &str, size: f32, directory: &Directory) -> Option<AnyElement> {
    let image = custom_emoji_image(key)?;
    let place = div().flex().flex_none().size(px(size));
    if let Some(entry) = directory.image(&image.url) {
        let picture = img(bounded(entry.path.clone()))
            .size(px(size))
            .object_fit(ObjectFit::Contain);
        return Some(
            place
                .debug_selector(|| ORG_EMOJI_TAG.into())
                .child(picture)
                .into_any_element(),
        );
    }
    (!directory.image_failed(&image.url)).then(|| place.into_any_element())
}

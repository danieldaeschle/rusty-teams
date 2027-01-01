use gpui_kit::*;

use super::avatar::square_avatar;
use crate::data::Directory;

/// The icon of an app, or the initials of its name until it is there.
pub fn app_picture(directory: &Directory, name: &str, url: Option<&str>, size: f32) -> AnyElement {
    let (name, radius) = (name.to_owned(), (size / 5.).round());
    let initials = move || square_avatar(&name, &name, size, radius).into_any_element();
    let source: Option<ImageSource> = url.and_then(|url| {
        if teams_core::is_account_image_url(url) {
            Some(directory.image(url)?.path.clone().into())
        } else {
            Some(url.to_owned().into())
        }
    });
    let Some(source) = source else {
        return initials();
    };
    div()
        .size(px(size))
        .flex_none()
        .rounded(px(radius))
        .overflow_hidden()
        .child(
            img(source)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_loading(initials.clone())
                .with_fallback(initials),
        )
        .into_any_element()
}

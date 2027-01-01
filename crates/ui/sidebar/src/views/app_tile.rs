//! The pictures of the user's apps in the app bar.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::*;
use image::{Frame, RgbaImage};
use teams_core::BarApp;

use super::avatar::square_avatar;
use crate::data::Directory;

/// An outline in the colour of the text, kept for each picture and colour.
#[derive(Default)]
struct Outlines(HashMap<(ImageId, u32), Arc<RenderImage>>);

impl Global for Outlines {}

fn source(directory: &Directory, url: &str) -> Option<Resource> {
    if teams_core::is_account_image_url(url) {
        Some(Resource::Path(directory.image(url)?.path.clone().into()))
    } else {
        Some(Resource::Uri(url.to_owned().into()))
    }
}

/// The coloured icon, or the initials of the name until it is there.
pub(super) fn app_icon(directory: &Directory, app: &BarApp, size: f32) -> AnyElement {
    let radius = (size / 5.).round();
    let name = app.app.name.clone();
    let initials = move || square_avatar(&name, &name, size, radius).into_any_element();
    let icon = (app.app.icon_url.as_deref()).and_then(|url| source(directory, url));
    let Some(icon) = icon else {
        return initials();
    };
    div()
        .size(px(size))
        .flex_none()
        .rounded(px(radius))
        .overflow_hidden()
        .child(
            img(ImageSource::Resource(icon))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_loading(initials.clone())
                .with_fallback(initials),
        )
        .into_any_element()
}

/// The outline, or the coloured icon of an app without one.
pub(super) fn app_outline(
    directory: &Directory,
    app: &BarApp,
    size: f32,
    color: Hsla,
) -> AnyElement {
    let outline = (app.outline_url.as_deref()).and_then(|url| source(directory, url));
    let Some(outline) = outline else {
        return app_icon(directory, app, size);
    };
    let tinted = move |window: &mut Window, cx: &mut App| {
        let picture = match window.use_asset::<ImgResourceLoader>(&outline, cx)? {
            Ok(picture) => picture,
            Err(error) => return Some(Err(error)),
        };
        let key = (picture.id, u32::from(Rgba::from(color)));
        if let Some(known) = cx.default_global::<Outlines>().0.get(&key) {
            return Some(Ok(known.clone()));
        }
        let drawn = in_color(&picture, color).map_or(picture, Arc::new);
        let outlines = &mut cx.default_global::<Outlines>().0;
        outlines.insert(key, drawn.clone());
        Some(Ok(drawn))
    };
    let (name, radius) = (app.app.name.clone(), (size / 5.).round());
    let initials = move || square_avatar(&name, &name, size, radius).into_any_element();
    img(ImageSource::Custom(Arc::new(tinted)))
        .size(px(size))
        .flex_none()
        .object_fit(ObjectFit::Contain)
        .with_loading(initials.clone())
        .with_fallback(initials)
        .into_any_element()
}

/// Outlines come in white on nothing. `None` for a picture without transparent parts, which
/// would become a plain square.
fn in_color(picture: &RenderImage, color: Hsla) -> Option<RenderImage> {
    let size = picture.size(0);
    let mut pixels = picture.as_bytes(0)?.to_vec();
    if pixels.chunks_exact(4).all(|pixel| pixel[3] > 0) {
        return None;
    }
    let color = Rgba::from(color);
    let part = |part: f32| (part * 255.).round() as u8;
    for pixel in pixels.chunks_exact_mut(4) {
        // Blue comes first.
        pixel[..3].copy_from_slice(&[part(color.b), part(color.g), part(color.r)]);
        pixel[3] = (f32::from(pixel[3]) * color.a).round() as u8;
    }
    let (width, height) = (i32::from(size.width), i32::from(size.height));
    let pixels = RgbaImage::from_raw(width as u32, height as u32, pixels)?;
    Some(RenderImage::new(vec![Frame::new(pixels)]))
}

#[cfg(test)]
mod tests {
    use gpui_kit::{RenderImage, hsla};
    use image::{Frame, RgbaImage};

    use super::in_color;

    fn picture(pixels: &[u8]) -> RenderImage {
        let pixels = RgbaImage::from_raw(2, 1, pixels.to_vec()).unwrap();
        RenderImage::new(vec![Frame::new(pixels)])
    }

    #[test]
    fn an_outline_takes_the_colour_and_keeps_its_shape() {
        let white = picture(&[255, 255, 255, 255, 255, 255, 255, 0]);
        let red = in_color(&white, hsla(0., 1., 0.5, 1.)).unwrap();
        assert_eq!(red.as_bytes(0).unwrap(), [0, 0, 255, 255, 0, 0, 255, 0]);
    }

    #[test]
    fn a_picture_that_fills_its_square_stays_as_it_is() {
        let solid = picture(&[1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(in_color(&solid, hsla(0., 1., 0.5, 1.)).is_none());
    }
}

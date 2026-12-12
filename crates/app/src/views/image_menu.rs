use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::*;

use super::image_memory::cached_image;
use super::image_viewer::{suggested_name, write_image};
use super::widgets::menu_icon;
use crate::downloads;
use crate::image_clipboard::ClipboardImage;

pub type ImageShare = Rc<dyn Fn(&mut App)>;

pub fn copy_image_file(path: PathBuf, cx: &mut App) {
    cx.spawn(async move |cx| {
        let image = cx
            .background_spawn(async move {
                std::fs::read(&path)
                    .ok()
                    .and_then(|bytes| ClipboardImage::from_bytes(&bytes))
            })
            .await;
        if let Some(image) = image {
            cx.update(|cx| image.write(cx));
        }
    })
    .detach();
}

fn download_image(
    name: &str,
    write: impl FnOnce(&Path) -> std::io::Result<()> + Send + 'static,
    cx: &mut App,
) {
    let receiver = cx.prompt_for_new_path(&downloads::downloads_directory(), Some(name));
    cx.background_spawn(async move {
        if let Ok(Ok(Some(target))) = receiver.await
            && let Err(error) = write(&target)
        {
            log::warn!("image download to {} failed: {error}", target.display());
        }
    })
    .detach();
}

#[derive(Clone)]
pub(crate) struct ImageMenuActions {
    pub copy: Rc<dyn Fn(&mut App)>,
    pub download: Rc<dyn Fn(&mut App)>,
    pub share: Option<ImageShare>,
}

pub(crate) fn fill_image_menu(popup: PopupMenu, actions: &ImageMenuActions) -> PopupMenu {
    let (copy, download) = (actions.copy.clone(), actions.download.clone());
    let popup = popup
        .item(
            PopupMenuItem::new("Copy image")
                .icon(menu_icon(IconName::Copy))
                .on_click(move |_, _, cx| copy(cx)),
        )
        .item(
            PopupMenuItem::new("Download")
                .icon(menu_icon(IconName::Download))
                .on_click(move |_, _, cx| download(cx)),
        );
    match actions.share.clone() {
        Some(share) => popup.item(
            PopupMenuItem::new("Share")
                .icon(menu_icon(IconName::Share))
                .on_click(move |_, _, cx| share(cx)),
        ),
        None => popup,
    }
}

pub fn with_image_menu(
    frame: Stateful<Div>,
    path: PathBuf,
    share: Option<ImageShare>,
) -> impl IntoElement {
    let download_path = path.clone();
    let actions = ImageMenuActions {
        copy: Rc::new(move |cx| copy_image_file(path.clone(), cx)),
        download: Rc::new(move |cx| {
            let source = download_path.clone();
            download_image(
                &suggested_name(&source, false),
                move |target| write_image(&source, target, 0),
                cx,
            );
        }),
        share,
    };
    image_context_menu(frame, move |_| Some(actions.clone()))
}

fn image_context_menu(
    frame: Stateful<Div>,
    actions: impl Fn(&App) -> Option<ImageMenuActions> + 'static,
) -> impl IntoElement {
    frame
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .context_menu(move |popup, _, cx| match actions(cx) {
            Some(actions) => fill_image_menu(popup, &actions),
            None => popup,
        })
}

pub(super) fn with_card_image_menu(
    frame: Stateful<Div>,
    url: String,
    share: Option<ImageShare>,
) -> impl IntoElement {
    image_context_menu(frame, move |cx| {
        let image = cached_image(&url, cx)?;
        let download = image.clone();
        Some(ImageMenuActions {
            copy: Rc::new(move |cx| copy_card_image(image.clone(), cx)),
            download: Rc::new(move |cx| {
                let image = download.clone();
                download_image(
                    "image.png",
                    move |target| std::fs::write(target, card_png(&image)?),
                    cx,
                );
            }),
            share: share.clone(),
        })
    })
}

fn card_png(image: &RenderImage) -> std::io::Result<Vec<u8>> {
    let size = image.size(0);
    let mut rgba = image
        .as_bytes(0)
        .ok_or_else(|| std::io::Error::other("missing image frame"))?
        .to_vec();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let mut png = Vec::new();
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut png),
        &rgba,
        size.width.0 as u32,
        size.height.0 as u32,
        image::ExtendedColorType::Rgba8,
    )
    .map_err(std::io::Error::other)?;
    Ok(png)
}

fn copy_card_image(image: Arc<RenderImage>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let result = cx
            .background_spawn(async move {
                ClipboardImage::from_bytes(&card_png(&image)?)
                    .ok_or_else(|| std::io::Error::other("invalid clipboard image"))
            })
            .await;
        match result {
            Ok(image) => cx.update(|cx| image.write(cx)),
            Err(error) => log::warn!("card image copy failed: {error}"),
        }
    })
    .detach();
}

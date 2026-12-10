use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::*;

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

fn download_image_file(source: PathBuf, cx: &mut App) {
    let name = suggested_name(&source, false);
    let receiver = cx.prompt_for_new_path(&downloads::downloads_directory(), Some(&name));
    cx.background_spawn(async move {
        if let Ok(Ok(Some(target))) = receiver.await {
            if let Err(error) = write_image(&source, &target, 0) {
                log::warn!("image download to {} failed: {error}", target.display());
            }
        }
    })
    .detach();
}

pub struct ImageMenuActions {
    pub copy: Rc<dyn Fn(&mut App)>,
    pub download: Rc<dyn Fn(&mut App)>,
    pub share: Option<ImageShare>,
}

pub fn fill_image_menu(popup: PopupMenu, actions: &ImageMenuActions) -> PopupMenu {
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

pub fn with_image_menu_actions(
    frame: Stateful<Div>,
    actions: ImageMenuActions,
) -> impl IntoElement {
    frame
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .context_menu(move |popup, _, _| fill_image_menu(popup, &actions))
}

pub fn with_image_menu(
    frame: Stateful<Div>,
    path: PathBuf,
    share: Option<ImageShare>,
) -> impl IntoElement {
    let download_path = path.clone();
    with_image_menu_actions(
        frame,
        ImageMenuActions {
            copy: Rc::new(move |cx| copy_image_file(path.clone(), cx)),
            download: Rc::new(move |cx| download_image_file(download_path.clone(), cx)),
            share,
        },
    )
}

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::*;

use app_ui_kit::list_cursor::TabStop as _;

use super::image_viewer::{suggested_name, write_image};
use super::widgets::menu_icon;
use crate::app_state::AppHandle;
use crate::downloads;
use crate::i18n::{tr, tr_with};
use crate::image_clipboard::ClipboardImage;

pub type ImageShare = Rc<dyn Fn(&mut App)>;

/// A notice in the main window, for a picture that has no viewer to tell it.
fn raise_notice(text: String, cx: &mut App) {
    if let Some(app) = cx.try_global::<AppHandle>().map(|handle| handle.0.clone()) {
        app.update(cx, |state, cx| state.raise_notice(text, None, cx));
    }
}

/// Copies the path when the picture itself cannot be copied, as the image viewer does.
pub fn copy_image_file(path: PathBuf, cx: &mut App) {
    if app_ui_kit::copy_guard::refused(cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let fallback = path.display().to_string();
        let image = cx
            .background_spawn(async move {
                std::fs::read(&path)
                    .ok()
                    .and_then(|bytes| ClipboardImage::from_bytes(&bytes))
            })
            .await;
        cx.update(|cx| match image {
            Some(image) => image.write(cx),
            None => {
                cx.write_to_clipboard(ClipboardItem::new_string(fallback));
                raise_notice(tr("image_viewer.path_copied"), cx);
            }
        });
    })
    .detach();
}

fn download_image(
    name: &str,
    write: impl FnOnce(&Path) -> std::io::Result<()> + Send + 'static,
    cx: &mut App,
) {
    let receiver = cx.prompt_for_new_path(&downloads::downloads_directory(), Some(name));
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(target))) = receiver.await else {
            return;
        };
        let written = cx.background_spawn(async move { write(&target) }).await;
        if let Err(error) = written {
            log::warn!("image download failed: {error}");
            cx.update(|cx| raise_notice(tr("image_viewer.save_failed"), cx));
        }
    })
    .detach();
}

pub(crate) struct ImageMenuActions {
    pub copy: Rc<dyn Fn(&mut App)>,
    pub download: Rc<dyn Fn(&mut App)>,
    pub share: Option<ImageShare>,
}

pub(crate) fn fill_image_menu(popup: PopupMenu, actions: &ImageMenuActions) -> PopupMenu {
    let (copy, download) = (actions.copy.clone(), actions.download.clone());
    let popup = popup
        .item(
            PopupMenuItem::new(tr("image_menu.copy"))
                .icon(menu_icon(IconName::Copy))
                .on_click(move |_, _, cx| copy(cx)),
        )
        .item(
            PopupMenuItem::new(tr("image_menu.download"))
                .icon(menu_icon(IconName::Download))
                .on_click(move |_, _, cx| download(cx)),
        );
    match actions.share.clone() {
        Some(share) => popup.item(
            PopupMenuItem::new(tr("image_menu.share"))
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
    image_context_menu(frame, actions)
}

fn image_context_menu(frame: Stateful<Div>, actions: ImageMenuActions) -> impl IntoElement {
    frame
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .menu_key_as_right_click()
        .context_menu(move |popup, _, _| fill_image_menu(popup, &actions))
}

pub fn with_card_image_menu(
    frame: Stateful<Div>,
    image: Arc<RenderImage>,
    share: Option<ImageShare>,
) -> impl IntoElement {
    let download = image.clone();
    image_context_menu(
        frame,
        ImageMenuActions {
            copy: Rc::new(move |cx| copy_card_image(image.clone(), cx)),
            download: Rc::new(move |cx| {
                let image = download.clone();
                download_image(
                    "image.png",
                    move |target| std::fs::write(target, card_png(&image)?),
                    cx,
                );
            }),
            share,
        },
    )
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
    if app_ui_kit::copy_guard::refused(cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let result = cx
            .background_spawn(async move {
                ClipboardImage::from_bytes(&card_png(&image)?)
                    .ok_or_else(|| std::io::Error::other("invalid clipboard image"))
            })
            .await;
        match result {
            Ok(image) => cx.update(|cx| image.write(cx)),
            Err(error) => {
                let detail = error.to_string();
                let text = tr_with("notice.generic_detail", &[("detail", &detail)]);
                cx.update(|cx| raise_notice(text, cx));
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::Store;

    use super::{copy_image_file, download_image};
    use crate::app_state::{AppHandle, AppState, Mode};
    use crate::i18n::tr;

    fn open_app(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let store = Arc::new(Store::open_in_memory().unwrap());
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            cx.set_global(AppHandle(app.clone()));
            app
        })
    }

    fn notice(app: &Entity<AppState>, cx: &mut TestAppContext) -> Option<String> {
        app.read_with(cx, |state, _| {
            state.notice.as_ref().map(|notice| notice.text.clone())
        })
    }

    #[gpui_kit::test]
    fn a_picture_that_is_not_saved_says_so(cx: &mut TestAppContext) {
        let app = open_app(cx);
        let folder = tempfile::tempdir().unwrap();
        for (target, expected) in [
            (folder.path().join("saved.png"), None),
            (
                folder.path().join("gone").join("saved.png"),
                Some(tr("image_viewer.save_failed")),
            ),
        ] {
            cx.update(|cx| {
                download_image("image.png", |target| std::fs::write(target, b"picture"), cx)
            });
            cx.simulate_new_path_selection(|_| Some(target));
            cx.run_until_parked();
            assert_eq!(notice(&app, cx), expected);
        }
    }

    #[gpui_kit::test]
    fn a_picture_that_cannot_be_copied_leaves_its_path(cx: &mut TestAppContext) {
        let app = open_app(cx);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("broken.png");
        std::fs::write(&path, b"no picture").unwrap();
        cx.update(|cx| copy_image_file(path.clone(), cx));
        cx.run_until_parked();
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied, Some(path.display().to_string()));
        assert_eq!(notice(&app, cx), Some(tr("image_viewer.path_copied")));
    }
}

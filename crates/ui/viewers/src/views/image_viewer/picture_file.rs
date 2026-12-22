use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui_kit::*;
use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::metadata::Orientation;
use image::{AnimationDecoder as _, DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};
use store::account::Account;
use tempfile::TempDir;

use super::ImageViewer;
use crate::account_context::TeamsContext;
use crate::app_state::AppState;
use crate::data::ImageEntry;
use crate::demo::demo_picture_file;
use crate::downloads::free_name;
use crate::i18n::{tr, tr_with};
use crate::image_view_gallery::PictureFile;
use crate::notice::short_error;
use crate::runtime;
use crate::views::text_viewer::{download_capped, is_too_large, too_large_text};

// The whole file is held in memory while it is checked.
const PICTURE_MAX_BYTES: u64 = 50 * 1024 * 1024;
/// For all frames of an animation together: GPUI holds every one, and a tiny file can have thousands.
const ANIMATION_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// GPUI draws nothing for a side over the texture limit: 16384 in Metal and Direct3D 11, less on
/// some Linux GPUs.
const DRAWN_MAX_SIDE: u32 = if cfg!(target_os = "linux") {
    8192
} else {
    16384
};
/// GPUI draws four bytes per pixel, whatever the file has. A tiny gray PNG can have 16384 x 16384.
const DRAWN_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const PICTURE_FOLDER: &str = "opened-pictures";
/// The personal context has its own: signing out the work account alone leaves it.
pub const PERSONAL_PICTURE_FOLDER: &str = "opened-pictures-personal";
const ABANDONED_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// In the account's data folder, so a sign-out removes it. A run with `--database` can go on during a
/// sign-out and would fill the folder again, so it has one of its own beside its database. Like that
/// database, it stays after a sign-out.
fn picture_folder(
    account: &Account,
    context: TeamsContext,
    database: Option<&Path>,
) -> Option<PathBuf> {
    let name = match context {
        TeamsContext::Work => PICTURE_FOLDER,
        TeamsContext::Personal => PERSONAL_PICTURE_FOLDER,
    };
    match database {
        Some(database) => Some(database.with_extension(PICTURE_FOLDER)),
        None => Some(account.data_local_dir()?.join(name)),
    }
}

/// Where the viewer saves; `None` for the system's temporary files, as in the demo.
fn save_folder(state: &AppState) -> Option<PathBuf> {
    if state.mode.demo {
        return None;
    }
    picture_folder(
        &state.account,
        state.mode.context,
        state.database.as_deref(),
    )
}

/// Removes the pictures that were handed to another app, or left by a crash, a week after their last
/// change: the other app may still have one open, or have saved into it.
pub fn remove_opened_pictures(account: &Account, database: Option<&Path>) {
    for context in [TeamsContext::Work, TeamsContext::Personal] {
        if let Some(folder) = picture_folder(account, context, database) {
            remove_abandoned(&folder, SystemTime::now());
        }
    }
}

fn remove_abandoned(parent: &Path, now: SystemTime) {
    for folder in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let folder = folder.path();
        let files = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        let last_change = files
            .map(|file| file.path())
            .chain([folder.clone()])
            .filter_map(|path| path.metadata().ok()?.modified().ok())
            .max();
        let age = last_change.and_then(|changed| now.duration_since(changed).ok());
        if age.is_some_and(|age| age > ABANDONED_AFTER) {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// The downloaded picture, in a folder of its own that goes away with the viewer.
pub(super) struct SavedPicture {
    folder: Arc<TempDir>,
    /// The file as it was downloaded.
    original: PathBuf,
    /// What is drawn: the original, or a copy turned upright and small enough to draw. The size is
    /// always the one of the original.
    entry: ImageEntry,
    /// Names the drawn file; new for every opening.
    key: String,
}

enum Phase {
    Loading,
    Ready(SavedPicture),
    /// Why the picture can't be shown.
    Refused(String),
}

/// The picture file the viewer was opened for.
pub(super) struct OpenFile {
    pub(super) card_url: String,
    pub(super) download: Rc<dyn Fn(&mut Window, &mut App)>,
    phase: Phase,
    abort: Option<tokio::task::AbortHandle>,
    _load: Option<Task<()>>,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        if let Some(abort) = &self.abort {
            abort.abort();
        }
    }
}

impl OpenFile {
    /// Starts the download. It runs on every opening: the file may have been replaced since.
    pub(super) fn open(
        file: PictureFile,
        app: &Entity<AppState>,
        cx: &mut Context<ImageViewer>,
    ) -> Self {
        let PictureFile {
            card,
            source,
            download,
        } = file;
        let mut open = OpenFile {
            card_url: card.open_url.clone(),
            download,
            phase: Phase::Loading,
            abort: None,
            _load: None,
        };
        let (demo, engine, parent) = {
            let state = app.read(cx);
            (state.mode.demo, state.engine.clone(), save_folder(state))
        };
        if card.size.is_some_and(|size| size > PICTURE_MAX_BYTES) {
            open.phase = Phase::Refused(too_large_text(PICTURE_MAX_BYTES));
            return open;
        }
        let fetched = if demo {
            None
        } else if let Some(engine) = engine {
            let (fetched, abort) = runtime::spawn_abortable(async move {
                download_capped(&engine, &card.open_url, &source, PICTURE_MAX_BYTES).await
            });
            open.abort = Some(abort);
            Some(fetched)
        } else {
            open.phase = Phase::Refused(tr("text_viewer.cant_preview"));
            return open;
        };
        let name = card.name;
        open._load = Some(cx.spawn(async move |this, cx| {
            let bytes = match fetched {
                None => Ok(demo_picture_file(&name)),
                Some(fetched) => match fetched.await {
                    Ok(Ok(bytes)) => Ok(bytes),
                    Ok(Err(error)) if is_too_large(&error) => {
                        Err(too_large_text(PICTURE_MAX_BYTES))
                    }
                    Ok(Err(error)) => Err(failed_text(&short_error(&error))),
                    Err(error) => Err(failed_text(&short_error(&error))),
                },
            };
            let phase = match bytes {
                Ok(bytes) => cx
                    .background_spawn(async move { save(&bytes, &name, parent.as_deref()) })
                    .await
                    .map_or_else(
                        || Phase::Refused(tr("text_viewer.cant_preview")),
                        Phase::Ready,
                    ),
                Err(reason) => Phase::Refused(reason),
            };
            this.update(cx, |viewer, cx| {
                if let Some(file) = &mut viewer.file {
                    file.phase = phase;
                }
                cx.notify();
            })
            .ok();
        }));
        open
    }

    pub(super) fn loading(&self) -> bool {
        matches!(self.phase, Phase::Loading)
    }

    pub(super) fn refusal(&self) -> Option<&str> {
        match &self.phase {
            Phase::Refused(reason) => Some(reason),
            _ => None,
        }
    }

    /// What is drawn once the file is in, with its key.
    pub(super) fn shown(&self) -> Option<(&str, &ImageEntry)> {
        match &self.phase {
            Phase::Ready(saved) => Some((&saved.key, &saved.entry)),
            _ => None,
        }
    }

    pub(super) fn original(&self) -> Option<&Path> {
        match &self.phase {
            Phase::Ready(saved) => Some(&saved.original),
            _ => None,
        }
    }

    /// The files stay on disk for as long as someone holds this.
    pub(super) fn folder(&self) -> Option<Arc<TempDir>> {
        match &self.phase {
            Phase::Ready(saved) => Some(saved.folder.clone()),
            _ => None,
        }
    }

    /// Another app may read the file after the viewer is closed. [`remove_opened_pictures`] cleans up.
    pub(super) fn keep_on_disk(&self) {
        std::mem::forget(self.folder());
    }
}

fn failed_text(detail: &str) -> String {
    tr_with("text_viewer.failed", &[("detail", detail)])
}

/// The picture turned as its EXIF data says, and whether that changed it. GPUI does the same when it
/// draws, but our rotation, copy and thumbnails ignore EXIF. `None` for a format we can't decode.
fn upright(bytes: &[u8]) -> Option<(DynamicImage, bool)> {
    let mut decoder = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    image::Limits::default()
        .reserve(decoder.total_bytes())
        .ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);
    Some((picture, orientation != Orientation::NoTransforms))
}

/// How many frames the picture has; `None` when they take more than `max_bytes` together. It decodes
/// one at a time and stops at the limit, or at a broken frame: the decoder may repeat that error
/// forever.
fn frame_count(bytes: &[u8], max_bytes: u64) -> Option<usize> {
    let (size, frames) = match image::guess_format(bytes) {
        Ok(ImageFormat::Gif) => match GifDecoder::new(Cursor::new(bytes)) {
            Ok(decoder) => (decoder.dimensions(), decoder.into_frames()),
            Err(_) => return None,
        },
        Ok(ImageFormat::WebP) => match WebPDecoder::new(Cursor::new(bytes)) {
            Ok(decoder) if decoder.has_animation() => (decoder.dimensions(), decoder.into_frames()),
            Ok(_) => return Some(1),
            Err(_) => return None,
        },
        _ => return Some(1),
    };
    let frame_bytes = u64::from(size.0) * u64::from(size.1) * 4;
    let allowed = (max_bytes / frame_bytes.max(1)) as usize;
    let mut count = 0;
    for frame in frames {
        if frame.is_err() || count == allowed {
            return None;
        }
        count += 1;
    }
    Some(count)
}

/// The size of the copy to draw instead of a picture that is too large for GPUI.
fn drawn_size((width, height): (u32, u32)) -> Option<(u32, u32)> {
    let bytes = f64::from(width) * f64::from(height) * 4.;
    let scale = (f64::from(DRAWN_MAX_SIDE) / f64::from(width.max(height)))
        .min((DRAWN_MAX_BYTES as f64 / bytes).sqrt());
    let scaled = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    (scale < 1.).then(|| (scaled(width), scaled(height)))
}

/// Writes the file under its own name, which the save dialog and other apps show. `parent`: where
/// its folder goes, by default the system's temporary files.
fn save(bytes: &[u8], name: &str, parent: Option<&Path>) -> Option<SavedPicture> {
    let (picture, turned) = upright(bytes)?;
    let frames = frame_count(bytes, ANIMATION_MAX_BYTES)?;
    let size = (picture.width(), picture.height());
    let smaller = drawn_size(size);
    if frames > 1 && (turned || smaller.is_some()) {
        // The copy to draw would be a still, which looks like the whole file.
        return None;
    }
    let folder = match parent {
        Some(parent) => {
            std::fs::create_dir_all(parent).ok()?;
            tempfile::tempdir_in(parent).ok()?
        }
        None => tempfile::tempdir().ok()?,
    };
    let original = folder.path().join(free_name(folder.path(), name));
    std::fs::write(&original, bytes).ok()?;
    let path = if turned || smaller.is_some() {
        let drawn = folder.path().join("drawn");
        std::fs::create_dir(&drawn).ok()?;
        let path = drawn.join(original.file_name()?);
        let picture = match smaller {
            Some((width, height)) => picture.thumbnail_exact(width, height),
            None => picture,
        };
        picture.save_with_format(&path, ImageFormat::Png).ok()?;
        path
    } else {
        original.clone()
    };
    Some(SavedPicture {
        key: path.display().to_string(),
        entry: ImageEntry {
            path,
            size: Some(size),
        },
        original,
        folder: Arc::new(folder),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use image::ImageFormat;
    use store::account::Account;

    use super::{
        ABANDONED_AFTER, DRAWN_MAX_SIDE, PICTURE_FOLDER, drawn_size, frame_count, remove_abandoned,
        save, save_folder,
    };
    use crate::account_context::TeamsContext;
    use crate::app_state::{AppState, Mode};

    /// A 4x2 JPEG whose EXIF data asks for `orientation`.
    fn jpeg_with_orientation(orientation: u8) -> Vec<u8> {
        let mut jpeg = Vec::new();
        image::RgbImage::new(4, 2)
            .write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg)
            .unwrap();
        let mut exif =
            b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
        jpeg.splice(2..2, exif);
        jpeg
    }

    #[test]
    fn a_picture_keeps_its_name_and_bytes() {
        let bytes = jpeg_with_orientation(1);
        let saved = save(&bytes, "beach.jpg", None).unwrap();
        assert_eq!(saved.original.file_name().unwrap(), "beach.jpg");
        assert_eq!(std::fs::read(&saved.original).unwrap(), bytes);
        assert_eq!(saved.entry.path, saved.original);
        assert_eq!(saved.entry.size, Some((4, 2)));
    }

    #[test]
    fn a_phone_photo_is_shown_upright_and_saved_as_it_was() {
        let bytes = jpeg_with_orientation(6);
        let saved = save(&bytes, "beach.jpg", None).unwrap();
        assert_eq!(saved.entry.size, Some((2, 4)));
        let shown = std::fs::read(&saved.entry.path).unwrap();
        let shown = image::load_from_memory(&shown).unwrap();
        assert_eq!((shown.width(), shown.height()), (2, 4));
        assert_eq!(std::fs::read(&saved.original).unwrap(), bytes);
    }

    #[test]
    fn a_file_name_cannot_leave_the_folder() {
        let saved = save(&jpeg_with_orientation(1), "../../evil.jpg", None).unwrap();
        assert_eq!(saved.original.parent(), Some(saved.folder.path()));
    }

    #[test]
    fn broken_and_unknown_files_are_refused() {
        let whole = jpeg_with_orientation(1);
        assert!(save(b"not a picture", "a.png", None).is_none());
        assert!(save(&[], "a.heic", None).is_none());
        assert!(save(&whole[..60], "a.jpg", None).is_none());
    }

    #[test]
    fn the_folder_goes_away_with_the_viewer() {
        let saved = save(&jpeg_with_orientation(1), "a.jpg", None).unwrap();
        let folder = saved.folder.path().to_path_buf();
        drop(saved);
        assert!(!folder.exists());
    }

    #[test]
    fn a_very_long_picture_is_drawn_smaller_and_saved_as_it_was() {
        let mut bytes = Vec::new();
        image::GrayImage::new(8, 20_000)
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        let saved = save(&bytes, "page.png", None).unwrap();
        assert_eq!(saved.entry.size, Some((8, 20_000)));
        let drawn = image::image_dimensions(&saved.entry.path).unwrap();
        assert_eq!(drawn.1, DRAWN_MAX_SIDE);
        assert_eq!(std::fs::read(&saved.original).unwrap(), bytes);
    }

    #[test]
    fn a_picture_with_too_many_pixels_is_drawn_smaller() {
        assert_eq!(drawn_size((8000, 6000)), None);
        let side = DRAWN_MAX_SIDE;
        assert_eq!(drawn_size((side * 2, 100)), Some((side, 50)));
        assert_eq!(drawn_size((16384, 16384)), Some((8192, 8192)));
    }

    #[test]
    fn pictures_of_other_apps_stay_for_a_week() {
        let parent = tempfile::tempdir().unwrap();
        let folder = parent.path().join("opened");
        let saved = save(&jpeg_with_orientation(1), "a.jpg", Some(&folder)).unwrap();
        assert!(saved.original.starts_with(&folder));
        let now = SystemTime::now();
        remove_abandoned(&folder, now);
        assert!(saved.original.exists());
        remove_abandoned(&folder, now + ABANDONED_AFTER + Duration::from_secs(60));
        assert!(!saved.original.exists());
    }

    #[test]
    fn a_run_with_a_custom_database_saves_beside_it_and_not_in_the_folder_of_the_account() {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, Mode::default());
        state.account = Account::named("picture-folder-test").unwrap();
        let data = state.account.data_local_dir().unwrap();
        assert_eq!(save_folder(&state), Some(data.join(PICTURE_FOLDER)));
        state.mode.context = TeamsContext::Personal;
        assert_eq!(
            save_folder(&state),
            Some(data.join("opened-pictures-personal"))
        );
        state.mode.context = TeamsContext::Work;
        state.database = Some(data.join("cache.sqlite3"));
        assert_eq!(
            save_folder(&state),
            Some(data.join("cache.opened-pictures"))
        );
        state.mode.demo = true;
        assert_eq!(save_folder(&state), None);
    }

    /// A GIF of `frames` frames of one pixel on a canvas of `side` x `side`.
    fn gif(side: u16, frames: usize) -> Vec<u8> {
        let [low, high] = side.to_le_bytes();
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[low, high, low, high, 0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
        for _ in 0..frames {
            gif.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0]);
        }
        gif.push(0x3b);
        gif
    }

    #[test]
    fn an_animation_that_would_fill_the_memory_is_refused() {
        let frame = 16 * 16 * 4;
        assert_eq!(frame_count(&gif(16, 20), 20 * frame), Some(20));
        assert_eq!(frame_count(&gif(16, 21), 20 * frame), None);
        assert_eq!(frame_count(&jpeg_with_orientation(1), 0), Some(1));
        assert!(save(&gif(16, 20), "wave.gif", None).is_some());
    }

    #[test]
    fn an_animation_too_wide_to_draw_is_refused_instead_of_shown_as_a_still() {
        let wide = |frames| {
            let mut bytes = gif(1, frames);
            bytes[6..8].copy_from_slice(&20_000u16.to_le_bytes());
            bytes
        };
        assert!(save(&wide(2), "wide.gif", None).is_none());
        assert!(save(&wide(1), "wide.gif", None).is_some());
    }

    /// An animated WebP of two frames of 4x2 whose EXIF data asks for `orientation`.
    fn webp_with_orientation(orientation: u8) -> Vec<u8> {
        let chunk = |name: &[u8; 4], data: &[u8]| {
            let mut chunk = name.to_vec();
            chunk.extend_from_slice(&(data.len() as u32).to_le_bytes());
            chunk.extend_from_slice(data);
            chunk.resize(chunk.len().next_multiple_of(2), 0);
            chunk
        };
        let mut still = Vec::new();
        image::RgbaImage::new(4, 2)
            .write_to(&mut Cursor::new(&mut still), ImageFormat::WebP)
            .unwrap();
        let picture = still.windows(4).position(|name| name == b"VP8L").unwrap();
        let mut frame = vec![0, 0, 0, 0, 0, 0, 3, 0, 0, 1, 0, 0, 100, 0, 0, 0];
        frame.extend_from_slice(&still[picture..]);
        let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
        let body = [
            b"WEBP".to_vec(),
            chunk(b"VP8X", &[0x1a, 0, 0, 0, 3, 0, 0, 1, 0, 0]),
            chunk(b"ANIM", &[0; 6]),
            chunk(b"ANMF", &frame),
            chunk(b"ANMF", &frame),
            chunk(b"EXIF", &exif),
        ]
        .concat();
        chunk(b"RIFF", &body)
    }

    #[test]
    fn an_animation_that_has_to_be_turned_is_refused_instead_of_shown_as_a_still() {
        assert!(save(&webp_with_orientation(1), "wave.webp", None).is_some());
        assert!(save(&webp_with_orientation(6), "wave.webp", None).is_none());
    }

    #[test]
    fn an_animation_with_a_broken_frame_is_refused() {
        let mut bytes = gif(16, 2);
        bytes.truncate(bytes.len() - 8);
        assert!(save(&bytes, "wave.gif", None).is_none());
    }
}

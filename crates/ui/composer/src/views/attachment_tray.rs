use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use app_ui_kit::spoken::{SpokenControl as _, joined, read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::Store;
use teams_core::{FileKind, FileReference, ShareRole, UploadedFile};

use super::file_badge::{file_badge, kind_description};
use super::widgets::icon;
use crate::format;
use crate::i18n::{tr, tr_with};
use crate::inline_image::{InlineFormat, image_dimensions, sniff_inline_format};
pub use crate::outgoing::{InlineImage, OutgoingFile, OutgoingImage};
use crate::remote_image::{RemoteImage, image_source};
use crate::theme;
use crate::views::image_memory::preview as scaled_preview;

pub const MAX_ATTACHMENTS: usize = 10;
/// Teams on the web sends a GIF over 20 MiB as a file and shrinks a larger pasted picture first.
pub const CHAT_INLINE_IMAGE_MAX_BYTES: u64 = 20 * 1024 * 1024;
const TEAMS_SHRINK_ABOVE_BYTES: u64 = 20 * 1024 * 1024;
const TEAMS_SHRINK_TARGET_BYTES: u64 = 12 * 1024 * 1024;
const TEAMS_MAX_IMAGE_SIDE: u32 = 10_000;
const TEAMS_JPEG_GENTLE_BELOW: f64 = 0.7;
const TEAMS_JPEG_KEPT_SHARE: f64 = 0.9;
/// A larger picture is sent unchanged rather than decoded into gigabytes to shrink it.
const REDRAW_MAX_DECODED_BYTES: u64 = 1 << 30;
/// Chromium's default for `canvas.toBlob("image/jpeg")`.
const CANVAS_JPEG_QUALITY: u8 = 92;
/// A channel message carries all its images in one Graph request of about 4 MB.
pub const CHANNEL_INLINE_IMAGE_MAX_BYTES: u64 = 1024 * 1024;
pub const CHANNEL_INLINE_TOTAL_MAX_BYTES: u64 = 5 * 512 * 1024;
pub const MAX_FILE_BYTES: u64 = 250 * 1024 * 1024;
const PASTED_IMAGE_STEM: &str = "pasted-image";
const PREVIEW_HEIGHT: f32 = 120.;
const PREVIEW_GAP: f32 = 4.;
const PREVIEW_RADIUS: f32 = 10.;
const CHIP_WIDTH: f32 = 220.;
const CHIP_HEIGHT: f32 = 52.;
const CHIP_BADGE_SIZE: f32 = 30.;
const REMOVE_SIZE: f32 = 18.;
const CHIP_REMOVE_SIZE: f32 = 28.;
const ACCESS_BUTTON_HEIGHT: f32 = 20.;
pub const ATTACHMENT_ACCESS_TAG: &str = "composer/attachment-access";
const TRAY_GAP: f32 = 8.;
const PROGRESS_HEIGHT: f32 = 2.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Classification {
    Inline(InlineFormat),
    File { sent_as_file: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    NewChat,
    /// Each image uploads to AMS on its own.
    Chat,
    /// A chat with people from another organization: images only, like Teams.
    ExternalChat,
    Channel,
}

impl Destination {
    pub fn of(conversation_id: Option<&str>, store: &Store) -> Self {
        match conversation_id.filter(|id| !id.is_empty()) {
            None => Self::NewChat,
            Some(id) if store.channel(id).ok().flatten().is_some() => Self::Channel,
            Some(_) => Self::Chat,
        }
    }

    fn fits_inline(self, size: u64, inline_used: u64) -> bool {
        match self {
            Self::NewChat | Self::Chat | Self::ExternalChat => size <= CHAT_INLINE_IMAGE_MAX_BYTES,
            Self::Channel => {
                size <= CHANNEL_INLINE_IMAGE_MAX_BYTES
                    && inline_used + size <= CHANNEL_INLINE_TOTAL_MAX_BYTES
            }
        }
    }
}

/// `inline_used` is the raw bytes of the images already inline in the tray.
pub fn classify(
    name: &str,
    bytes: &[u8],
    inline_used: u64,
    destination: Destination,
) -> Classification {
    let size = bytes.len() as u64;
    match sniff_inline_format(bytes) {
        Some(format) if destination.fits_inline(size, inline_used) => {
            Classification::Inline(format)
        }
        Some(_) => Classification::File { sent_as_file: true },
        None => Classification::File {
            sent_as_file: FileKind::from_name(name) == FileKind::Image,
        },
    }
}

pub fn inline_image(name: String, bytes: Vec<u8>) -> Option<InlineImage> {
    let format = sniff_inline_format(&bytes)?;
    let dimensions = image_dimensions(format, &bytes);
    Some(InlineImage {
        name,
        image: Arc::new(Image::from_bytes(format.image_format(), bytes)),
        dimensions,
        alt: None,
    })
}

pub fn limit_notice(dropped: usize) -> String {
    let max = MAX_ATTACHMENTS.to_string();
    if dropped == 1 {
        tr_with("attachments.limit_one", &[("max", &max)])
    } else {
        tr_with(
            "attachments.limit_many",
            &[("max", &max), ("dropped", &dropped.to_string())],
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadState {
    Uploading(u8),
    Done(DoneFile),
    Failed,
    Sharing(UploadedFile),
    ShareFailed(UploadedFile),
}

/// `uploaded` is known for files the app uploaded, so an unsent one can be deleted again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoneFile {
    pub reference: FileReference,
    pub uploaded: Option<UploadedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadResult {
    Done(DoneFile),
    /// Sent without access for the chat members, like Teams does for a guest's file that the
    /// home tenant may not share outside.
    NotShared(DoneFile),
    ShareFailed(UploadedFile),
    Failed,
}

/// How a share ended, separate from the Graph error so the tray can be tested without a session.
pub(crate) enum ShareEnd {
    Linked(Option<String>),
    Denied,
    Failed,
}

pub(crate) fn result_of_share(
    uploaded: UploadedFile,
    mut reference: FileReference,
    end: ShareEnd,
) -> UploadResult {
    match end {
        ShareEnd::Linked(link) => {
            if let Some(link) = link.filter(|link| !link.is_empty()) {
                reference.content_url = link;
            }
            UploadResult::Done(DoneFile {
                reference,
                uploaded: Some(uploaded),
            })
        }
        ShareEnd::Denied => UploadResult::NotShared(DoneFile {
            reference,
            uploaded: Some(uploaded),
        }),
        ShareEnd::Failed => UploadResult::ShareFailed(uploaded),
    }
}

impl UploadState {
    fn uploaded(&self) -> Option<UploadedFile> {
        match self {
            UploadState::Done(done) => done.uploaded.clone(),
            UploadState::Sharing(uploaded) | UploadState::ShareFailed(uploaded) => {
                Some(uploaded.clone())
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum ItemKind {
    Reading,
    Image {
        image: Arc<Image>,
        dimensions: Option<(u32, u32)>,
    },
    Remote(RemoteImage),
    File {
        bytes: Arc<Vec<u8>>,
        upload: UploadState,
        sent_as_file: bool,
    },
}

#[derive(Debug, Clone)]
pub struct TrayItem {
    pub id: u64,
    pub name: String,
    pub size: u64,
    pub kind: ItemKind,
    /// What a picture shows, for people who cannot see it.
    alt: Option<String>,
    /// Was put away before, so it belongs to the chat and not to what is written now.
    waited: bool,
    /// What the people of the chat may do with the file. None when they got no access.
    access: Option<ShareRole>,
}

impl ItemKind {
    /// Shown inline in the text instead of as a chip.
    fn is_object(&self) -> bool {
        matches!(self, ItemKind::Image { .. } | ItemKind::Remote(_))
    }
}

impl TrayItem {
    /// None while the file is on its way, and for a file whose access cannot change here: one in
    /// the home tenant goes out as a link that only lets people view it.
    fn access(&self) -> Option<(ShareRole, &UploadedFile)> {
        let ItemKind::File {
            upload: UploadState::Done(done),
            ..
        } = &self.kind
        else {
            return None;
        };
        let uploaded = done.uploaded.as_ref().filter(|file| !file.home_drive)?;
        Some((self.access?, uploaded))
    }

    fn blocks_send(&self) -> bool {
        match &self.kind {
            ItemKind::Reading => true,
            ItemKind::Image { .. } | ItemKind::Remote(_) => false,
            ItemKind::File { upload, .. } => !matches!(upload, UploadState::Done(_)),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PreviewImage {
    Inline {
        image: Arc<Image>,
        dimensions: Option<(u32, u32)>,
    },
    Remote(RemoteImage),
    /// A picture of the edited message, from the app's picture cache.
    Sent {
        path: PathBuf,
        dimensions: Option<(u32, u32)>,
    },
}

impl PreviewImage {
    fn dimensions(&self) -> Option<(u32, u32)> {
        match self {
            PreviewImage::Inline { dimensions, .. } | PreviewImage::Sent { dimensions, .. } => {
                *dimensions
            }
            PreviewImage::Remote(remote) => Some((remote.width, remote.height)),
        }
    }
}

pub type ImageAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// The button for the alt text on a picture that is uploaded with the message.
pub struct AltButton {
    pub written: bool,
    pub open: ImageAction,
}

#[derive(Debug, Clone)]
pub enum JobKind {
    Upload,
    Share(UploadedFile),
}

#[derive(Debug, Clone)]
pub struct UploadJob {
    pub id: u64,
    pub name: String,
    pub bytes: Arc<Vec<u8>>,
    pub kind: JobKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedFile {
    pub bytes: Vec<u8>,
    pub dimensions: Option<(u32, u32)>,
    pub file_name: Option<String>,
}

impl LoadedFile {
    pub fn new(bytes: Vec<u8>) -> Self {
        let dimensions =
            sniff_inline_format(&bytes).and_then(|format| image_dimensions(format, &bytes));
        LoadedFile {
            bytes,
            dimensions,
            file_name: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AttachmentTray {
    items: Vec<TrayItem>,
    next_id: u64,
    notice: Option<String>,
    put_away: HashMap<String, PutAway>,
}

/// The files of a chat that is not open. Their uploads go on.
#[derive(Debug, Clone, Default)]
struct PutAway {
    items: Vec<TrayItem>,
    notice: Option<String>,
}

impl AttachmentTray {
    /// Keeps the files under `place`, the draft they belong to. A picture is part of the text,
    /// and a file still being read could turn out to be one: the caller decides about them.
    pub fn put_away(&mut self, place: String) {
        self.put_away_if(place, |_| true);
    }

    /// Like `put_away`, but only for the files that were put away before.
    pub fn put_away_again(&mut self, place: String) {
        self.put_away_if(place, |item| item.waited);
    }

    fn put_away_if(&mut self, place: String, wanted: impl Fn(&TrayItem) -> bool) {
        let (mut files, others): (Vec<_>, Vec<_>) = self
            .items
            .drain(..)
            .partition(|item| matches!(item.kind, ItemKind::File { .. }) && wanted(item));
        self.items = others;
        if !files.is_empty() {
            for file in &mut files {
                file.waited = true;
            }
            let kept = self.put_away.entry(place).or_default();
            kept.items.extend(files);
            kept.notice = self.notice.take().or(kept.notice.take());
        }
    }

    /// Puts the files of `place` back into the tray.
    pub fn take_back(&mut self, place: &str) {
        if let Some(kept) = self.put_away.remove(place) {
            self.items.extend(kept.items);
            self.notice = kept.notice;
        }
    }

    /// The chat of `old` goes on as `new`.
    pub fn move_put_away(&mut self, old: &str, new: String) {
        if let Some(kept) = self.put_away.remove(old) {
            let target = self.put_away.entry(new).or_default();
            target.items.extend(kept.items);
            target.notice = kept.notice.or(target.notice.take());
        }
    }

    /// The message of `place` went out with these files.
    pub fn forget_sent(&mut self, place: &str, attachment_ids: &[String]) {
        let Some(kept) = self.put_away.get_mut(place) else {
            return;
        };
        kept.items.retain(|item| {
            !matches!(&item.kind, ItemKind::File { upload: UploadState::Done(done), .. }
                if attachment_ids.contains(&done.reference.attachment_id))
        });
        if kept.items.is_empty() {
            self.put_away.remove(place);
        }
    }

    /// The drafts with files that were put away.
    pub fn places(&self) -> impl Iterator<Item = &str> {
        self.put_away.keys().map(String::as_str)
    }

    pub fn is_put_away(&self, id: u64) -> bool {
        let mut kept = self.put_away.values().flat_map(|kept| &kept.items);
        kept.any(|item| item.id == id)
    }

    /// An empty tray whose ids go on after those of `other`.
    pub fn after(other: &Self) -> Self {
        Self {
            next_id: other.next_id,
            ..Self::default()
        }
    }

    pub fn resume_after(&mut self, other: &Self) {
        self.next_id = self.next_id.max(other.next_id);
    }

    pub fn holds(&self, id: u64) -> bool {
        self.items.iter().any(|item| item.id == id) || self.is_put_away(id)
    }

    pub fn items(&self) -> &[TrayItem] {
        &self.items
    }

    pub fn has_chips(&self) -> bool {
        self.items.iter().any(|item| !item.kind.is_object())
    }

    pub fn is_reading(&self, id: u64) -> bool {
        self.items
            .iter()
            .any(|item| item.id == id && matches!(item.kind, ItemKind::Reading))
    }

    pub fn image(&self, id: u64) -> Option<PreviewImage> {
        self.items.iter().find_map(|item| match &item.kind {
            ItemKind::Image { image, dimensions } if item.id == id => Some(PreviewImage::Inline {
                image: image.clone(),
                dimensions: *dimensions,
            }),
            ItemKind::Remote(remote) if item.id == id => Some(PreviewImage::Remote(remote.clone())),
            _ => None,
        })
    }

    pub fn alt(&self, id: u64) -> Option<&str> {
        let item = self.items.iter().find(|item| item.id == id)?;
        item.alt.as_deref()
    }

    pub fn set_alt(&mut self, id: u64, alt: Option<String>) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.alt = alt.filter(|alt| !alt.trim().is_empty());
        }
    }

    /// `None` when the tray is full.
    pub fn add_remote(&mut self, remote: RemoteImage) -> Option<u64> {
        self.notice = None;
        if self.items.len() >= MAX_ATTACHMENTS {
            self.notice = Some(limit_notice(1));
            return None;
        }
        Some(self.push(remote.title.clone(), 0, ItemKind::Remote(remote)))
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn blocks_send(&self) -> bool {
        self.items.iter().any(TrayItem::blocks_send)
    }

    fn push(&mut self, name: String, size: u64, kind: ItemKind) -> u64 {
        self.next_id += 1;
        self.items.push(TrayItem {
            id: self.next_id,
            name,
            size,
            kind,
            alt: None,
            waited: false,
            access: Some(ShareRole::Read),
        });
        self.next_id
    }

    /// A file already in the cloud goes out by reference; it was never uploaded, so removing it deletes nothing.
    pub fn add_cloud_file(
        &mut self,
        name: String,
        size: u64,
        reference: FileReference,
    ) -> Option<u64> {
        self.notice = None;
        if self.items.len() >= MAX_ATTACHMENTS {
            self.notice = Some(limit_notice(1));
            return None;
        }
        let kind = ItemKind::File {
            bytes: Arc::new(Vec::new()),
            upload: UploadState::Done(DoneFile {
                reference,
                uploaded: None,
            }),
            sent_as_file: false,
        };
        Some(self.push(name, size, kind))
    }

    pub fn set_notice(&mut self, notice: String) {
        self.notice = Some(notice);
    }

    /// Items beyond the limit are dropped; the ids returned belong to the first names.
    pub fn add_pending(&mut self, names: &[String]) -> Vec<u64> {
        self.notice = None;
        let accepted = names
            .len()
            .min(MAX_ATTACHMENTS.saturating_sub(self.items.len()));
        let ids = names[..accepted]
            .iter()
            .map(|name| self.push(name.clone(), 0, ItemKind::Reading))
            .collect();
        if accepted < names.len() {
            self.notice = Some(limit_notice(names.len() - accepted));
        }
        ids
    }

    /// Whether a proposal's attachments fit next to the files that stay. Says so when they don't.
    pub fn check_room(&mut self, needed: usize) -> bool {
        let kept = self.items.iter().filter(|item| !item.kind.is_object());
        let over = (kept.count() + needed).saturating_sub(MAX_ATTACHMENTS);
        if over > 0 {
            self.notice = Some(limit_notice(over));
        }
        over == 0
    }

    /// Keep explicitly attached files as documents even if their bytes look like an image.
    pub fn add_document(&mut self, name: String, bytes: Arc<Vec<u8>>) -> Option<UploadJob> {
        let id = *self.add_pending(std::slice::from_ref(&name)).first()?;
        let position = self.items.len() - 1;
        Some(self.start_file(position, id, name, bytes, false))
    }

    fn start_file(
        &mut self,
        position: usize,
        id: u64,
        name: String,
        bytes: Arc<Vec<u8>>,
        sent_as_file: bool,
    ) -> UploadJob {
        let item = &mut self.items[position];
        item.name = name.clone();
        item.size = bytes.len() as u64;
        item.kind = ItemKind::File {
            bytes: bytes.clone(),
            upload: UploadState::Uploading(0),
            sent_as_file,
        };
        UploadJob {
            id,
            name,
            bytes,
            kind: JobKind::Upload,
        }
    }

    /// Returns the upload to start when the item turned out to be a file.
    pub fn finish_reading(
        &mut self,
        id: u64,
        loaded: LoadedFile,
        destination: Destination,
    ) -> Option<UploadJob> {
        let position = self
            .items
            .iter()
            .position(|item| item.id == id && matches!(item.kind, ItemKind::Reading))?;
        let name = loaded
            .file_name
            .clone()
            .unwrap_or_else(|| self.items[position].name.clone());
        let size = loaded.bytes.len() as u64;
        match classify(&name, &loaded.bytes, self.inline_bytes(), destination) {
            Classification::Inline(format) => {
                let item = &mut self.items[position];
                item.name = name;
                item.size = size;
                item.kind = ItemKind::Image {
                    image: Arc::new(Image::from_bytes(format.image_format(), loaded.bytes)),
                    dimensions: loaded.dimensions,
                };
                None
            }
            Classification::File { .. } if destination == Destination::NewChat => {
                self.items.remove(position);
                self.notice = Some(tr("calls.notice.files_later"));
                None
            }
            Classification::File { .. } if destination == Destination::ExternalChat => {
                self.items.remove(position);
                self.notice = Some(tr("attachments.files_external"));
                None
            }
            Classification::File { sent_as_file } => {
                Some(self.start_file(position, id, name, Arc::new(loaded.bytes), sent_as_file))
            }
        }
    }

    pub fn fail_reading(&mut self, id: u64, message: String) {
        let before = self.items.len();
        self.items.retain(|item| item.id != id);
        if self.items.len() != before {
            self.notice = Some(message);
        }
    }

    pub fn set_progress(&mut self, id: u64, percent: u8) {
        if let Some(ItemKind::File { upload, .. }) = self.kind_of_mut(id)
            && matches!(upload, UploadState::Uploading(_))
        {
            *upload = UploadState::Uploading(percent.min(100));
        }
    }

    /// The bytes are on the server; from here removing the item must delete them.
    /// Returns the file back when its item is gone, so the caller can delete it.
    pub fn mark_uploaded(&mut self, id: u64, uploaded: UploadedFile) -> Option<UploadedFile> {
        if !self.holds(id) {
            return Some(uploaded);
        }
        if let Some(ItemKind::File { upload, .. }) = self.kind_of_mut(id)
            && matches!(upload, UploadState::Uploading(_))
        {
            *upload = UploadState::Sharing(uploaded);
        }
        None
    }

    /// Returns the uploaded file of a result whose item is gone, so the caller can delete it.
    pub fn finish_upload(&mut self, id: u64, result: UploadResult) -> Option<UploadedFile> {
        if !self.holds(id) {
            return match result {
                UploadResult::Done(done) | UploadResult::NotShared(done) => done.uploaded,
                UploadResult::ShareFailed(uploaded) => Some(uploaded),
                UploadResult::Failed => None,
            };
        }
        let not_shared = matches!(result, UploadResult::NotShared(_));
        if let Some(ItemKind::File { upload, .. }) = self.kind_of_mut(id)
            && matches!(upload, UploadState::Uploading(_) | UploadState::Sharing(_))
        {
            *upload = match result {
                UploadResult::Done(done) | UploadResult::NotShared(done) => UploadState::Done(done),
                UploadResult::ShareFailed(uploaded) => UploadState::ShareFailed(uploaded),
                UploadResult::Failed => UploadState::Failed,
            };
            if not_shared {
                *self.notice_of_mut(id) = Some(tr("attachments.not_shared"));
                self.set_access(id, None);
            }
        }
        None
    }

    pub fn retry(&mut self, id: u64) -> Option<UploadJob> {
        self.notice = None;
        let item = self.items.iter_mut().find(|item| item.id == id)?;
        let ItemKind::File { bytes, upload, .. } = &mut item.kind else {
            return None;
        };
        match upload.clone() {
            UploadState::Failed => *upload = UploadState::Uploading(0),
            UploadState::ShareFailed(uploaded) => *upload = UploadState::Sharing(uploaded),
            _ => return None,
        }
        let kind = match upload {
            UploadState::Sharing(uploaded) => JobKind::Share(uploaded.clone()),
            _ => JobKind::Upload,
        };
        Some(UploadJob {
            id,
            name: item.name.clone(),
            bytes: bytes.clone(),
            kind,
        })
    }

    /// The attachment id of a file that is ready to go out.
    pub fn file_id(&self, id: u64) -> Option<String> {
        let item = self.items.iter().find(|item| item.id == id)?;
        match &item.kind {
            ItemKind::File {
                upload: UploadState::Done(done),
                ..
            } => Some(done.reference.attachment_id.clone()),
            _ => None,
        }
    }

    /// Returns the uploaded file of the removed item, which was never sent.
    pub fn remove(&mut self, id: u64) -> Option<UploadedFile> {
        self.notice = None;
        let position = self.items.iter().position(|item| item.id == id)?;
        match self.items.remove(position).kind {
            ItemKind::File { upload, .. } => upload.uploaded(),
            _ => None,
        }
    }

    /// A message on its way points at these files, so removing their chips deletes nothing.
    pub fn hand_over_files(&mut self) -> Vec<(u64, UploadedFile)> {
        self.items
            .iter_mut()
            .filter_map(|item| match &mut item.kind {
                ItemKind::File {
                    upload: UploadState::Done(done),
                    ..
                } => Some((item.id, done.uploaded.take()?)),
                _ => None,
            })
            .collect()
    }

    /// The message did not go out. A file whose chip is gone stays in the cloud, because Teams
    /// may have taken the message although the answer got lost.
    pub fn take_back_files(&mut self, files: Vec<(u64, UploadedFile)>) {
        for (id, uploaded) in files {
            if let Some(ItemKind::File {
                upload: UploadState::Done(done),
                ..
            }) = self.kind_of_mut(id)
            {
                done.uploaded = Some(uploaded);
            }
        }
    }

    /// Returns the uploaded files that were dropped unsent.
    pub fn clear(&mut self) -> Vec<UploadedFile> {
        self.notice = None;
        self.items
            .drain(..)
            .filter_map(|item| match item.kind {
                ItemKind::File { upload, .. } => upload.uploaded(),
                _ => None,
            })
            .collect()
    }

    pub fn keep_images_only(&mut self) -> Vec<UploadedFile> {
        self.notice = None;
        let (images, others): (Vec<_>, Vec<_>) =
            self.items.drain(..).partition(|item| item.kind.is_object());
        self.items = images;
        others
            .into_iter()
            .filter_map(|item| match item.kind {
                ItemKind::File { upload, .. } => upload.uploaded(),
                _ => None,
            })
            .collect()
    }

    /// Takes the file chips out, keeping images; returns their ids and what already uploaded.
    pub fn take_files(&mut self) -> (Vec<u64>, Vec<UploadedFile>) {
        let (files, kept): (Vec<_>, Vec<_>) = self
            .items
            .drain(..)
            .partition(|item| matches!(item.kind, ItemKind::File { .. }));
        self.items = kept;
        let ids = files.iter().map(|item| item.id).collect();
        let uploaded = files
            .into_iter()
            .filter_map(|item| match item.kind {
                ItemKind::File { upload, .. } => upload.uploaded(),
                _ => None,
            })
            .collect();
        (ids, uploaded)
    }

    fn inline_bytes(&self) -> u64 {
        self.items
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::Image { .. }))
            .map(|item| item.size)
            .sum()
    }

    pub fn restore(&mut self, images: &[OutgoingImage], files: &[OutgoingFile]) -> Vec<u64> {
        self.clear();
        let image_ids = images
            .iter()
            .map(|image| match image {
                OutgoingImage::Inline(inline) => {
                    let id = self.push(
                        inline.name.clone(),
                        inline.image.bytes.len() as u64,
                        ItemKind::Image {
                            image: inline.image.clone(),
                            dimensions: inline.dimensions,
                        },
                    );
                    self.set_alt(id, inline.alt.clone());
                    id
                }
                OutgoingImage::Remote(remote) => {
                    self.push(remote.title.clone(), 0, ItemKind::Remote(remote.clone()))
                }
            })
            .collect();
        for file in files {
            let id = self.push(
                file.name.clone(),
                file.size,
                ItemKind::File {
                    bytes: Arc::new(Vec::new()),
                    upload: UploadState::Done(DoneFile {
                        reference: file.reference.clone(),
                        uploaded: file.uploaded.clone(),
                    }),
                    sent_as_file: false,
                },
            );
            self.set_access(id, file.access);
        }
        image_ids
    }

    pub fn images_in(&self, ids: &[u64]) -> Vec<OutgoingImage> {
        ids.iter()
            .filter_map(|id| {
                let item = self.items.iter().find(|item| item.id == *id)?;
                match &item.kind {
                    ItemKind::Image { image, dimensions } => {
                        Some(OutgoingImage::Inline(InlineImage {
                            name: item.name.clone(),
                            image: image.clone(),
                            dimensions: *dimensions,
                            alt: item.alt.clone(),
                        }))
                    }
                    ItemKind::Remote(remote) => Some(OutgoingImage::Remote(remote.clone())),
                    _ => None,
                }
            })
            .collect()
    }

    pub fn discard_images_except(&mut self, kept: &[u64]) {
        self.items
            .retain(|item| !item.kind.is_object() || kept.contains(&item.id));
    }

    pub fn set_access(&mut self, id: u64, access: Option<ShareRole>) {
        let kept = self.put_away.values_mut().flat_map(|kept| &mut kept.items);
        if let Some(item) = self.items.iter_mut().chain(kept).find(|item| item.id == id) {
            item.access = access;
        }
    }

    pub fn outgoing_files(&self) -> Vec<OutgoingFile> {
        self.items
            .iter()
            .filter_map(|item| match &item.kind {
                ItemKind::File {
                    upload: UploadState::Done(done),
                    ..
                } => Some(OutgoingFile {
                    name: item.name.clone(),
                    size: item.size,
                    kind: FileKind::from_name(&item.name),
                    reference: done.reference.clone(),
                    uploaded: done.uploaded.clone(),
                    access: item.access().map(|(role, _)| role),
                }),
                _ => None,
            })
            .collect()
    }

    fn kind_of_mut(&mut self, id: u64) -> Option<&mut ItemKind> {
        let kept = self.put_away.values_mut().flat_map(|kept| &mut kept.items);
        self.items
            .iter_mut()
            .chain(kept)
            .find(|item| item.id == id)
            .map(|item| &mut item.kind)
    }

    /// The notice of the chat that has this item.
    fn notice_of_mut(&mut self, id: u64) -> &mut Option<String> {
        let mut kept = self.put_away.values_mut();
        let kept = kept.find(|kept| kept.items.iter().any(|item| item.id == id));
        kept.map_or(&mut self.notice, |kept| &mut kept.notice)
    }
}

pub fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub fn discard_uploaded(
    engine: Option<Arc<crate::backend::Engine>>,
    personal: Option<session::Session>,
    files: Vec<UploadedFile>,
) {
    let Some(engine) = engine else {
        let Some(session) = personal else {
            return;
        };
        for file in files {
            let session = session.clone();
            drop(crate::runtime::spawn(async move {
                let _ = chatsvc::personal::delete_file(&session, &file.item_id).await;
            }));
        }
        return;
    };
    for file in files {
        let engine = engine.clone();
        drop(crate::runtime::spawn(async move {
            let _ = engine.discard_attachment(&file).await;
        }));
    }
}

pub fn names_of(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|path| display_name(path)).collect()
}

pub fn read_attachment(path: &Path) -> Result<LoadedFile, String> {
    let name = display_name(path);
    let unreadable = || tr_with("attachments.read_failed", &[("name", &name)]);
    let metadata = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !metadata.is_file() {
        return Err(unreadable());
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(tr_with(
            "attachments.too_large",
            &[
                ("name", &name),
                ("size", &(MAX_FILE_BYTES / (1024 * 1024)).to_string()),
            ],
        ));
    }
    let bytes = std::fs::read(path).map_err(|_| unreadable())?;
    if bytes.is_empty() {
        return Err(tr_with("attachments.empty_file", &[("name", &name)]));
    }
    Ok(LoadedFile::new(bytes))
}

pub fn pasted_image_name() -> String {
    format!("{PASTED_IMAGE_STEM}.png")
}

/// Formats the app cannot send inline (bitmaps from the Windows clipboard) become PNG.
/// A channel keeps the picture as pasted: over the Graph limits it goes as the original file.
pub fn prepare_pasted_image(pasted: Image, destination: Destination) -> Result<LoadedFile, String> {
    let unreadable = || tr_with("attachments.read_failed", &[("name", &pasted_image_name())]);
    let bytes = match pasted.format {
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::Webp => pasted.bytes,
        ImageFormat::Bmp => {
            let decoded =
                image::load_from_memory_with_format(&pasted.bytes, image::ImageFormat::Bmp)
                    .map_err(|_| unreadable())?;
            let mut png = Vec::new();
            decoded
                .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
                .map_err(|_| unreadable())?;
            png
        }
        _ => return Err(unreadable()),
    };
    let bytes = match destination {
        Destination::Channel => bytes,
        Destination::NewChat | Destination::Chat | Destination::ExternalChat => {
            shrink_like_teams(bytes)
        }
    };
    let extension = match sniff_inline_format(&bytes) {
        Some(InlineFormat::Jpeg) => "jpg",
        Some(InlineFormat::Gif) => "gif",
        Some(InlineFormat::Webp) => "webp",
        Some(InlineFormat::Png) | None => "png",
    };
    Ok(LoadedFile {
        file_name: Some(format!("{PASTED_IMAGE_STEM}.{extension}")),
        ..LoadedFile::new(bytes)
    })
}

/// Like Teams on the web, a shrunk GIF is redrawn as a PNG.
fn shrink_like_teams(bytes: Vec<u8>) -> Vec<u8> {
    let Some(format) = sniff_inline_format(&bytes) else {
        return bytes;
    };
    let size = bytes.len() as u64;
    if format == InlineFormat::Gif && size > CHAT_INLINE_IMAGE_MAX_BYTES {
        return bytes;
    }
    let Some((width, height)) = image_dimensions(format, &bytes) else {
        return bytes;
    };
    let scale = teams_scale(width, height, size, format);
    if scale >= 1. {
        return bytes;
    }
    match redrawn(&bytes, format, scale) {
        Some(redrawn) if redrawn.len() as u64 <= CHAT_INLINE_IMAGE_MAX_BYTES.max(size) => redrawn,
        _ => bytes,
    }
}

/// Port of `R` in the Teams web client's image util.
fn teams_scale(width: u32, height: u32, size: u64, format: InlineFormat) -> f64 {
    let mut scale = 1.;
    if size > TEAMS_SHRINK_ABOVE_BYTES {
        let size = size as f64;
        scale = if format == InlineFormat::Jpeg {
            let ratio = TEAMS_SHRINK_ABOVE_BYTES as f64 / size;
            if ratio < TEAMS_JPEG_GENTLE_BELOW {
                ratio + (1. - ratio) * TEAMS_JPEG_KEPT_SHARE
            } else {
                ratio
            }
        } else {
            (TEAMS_SHRINK_TARGET_BYTES as f64 / size).sqrt()
        };
    }
    let longest = width.max(height);
    if longest > TEAMS_MAX_IMAGE_SIDE {
        scale = scale.min(f64::from(TEAMS_MAX_IMAGE_SIDE) / f64::from(longest));
    }
    if longest > 0 {
        scale = scale.max(1. / f64::from(longest));
    }
    scale
}

fn redrawn(bytes: &[u8], format: InlineFormat, scale: f64) -> Option<Vec<u8>> {
    use image::ImageDecoder as _;
    let decoder_format = format.decoder_format().unwrap_or(image::ImageFormat::Gif);
    let mut decoder = image::ImageReader::with_format(Cursor::new(bytes), decoder_format)
        .into_decoder()
        .ok()?;
    if decoder.total_bytes() > REDRAW_MAX_DECODED_BYTES {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);
    let side = |length: u32| ((f64::from(length) * scale) as u32).max(1);
    let (width, height) = (side(picture.width()), side(picture.height()));
    let filter = image::imageops::FilterType::Triangle;
    let picture = if picture.color().has_alpha() {
        let mut pixels = picture.into_rgba8();
        pixels.pixels_mut().for_each(premultiply);
        let mut pixels = image::imageops::resize(&pixels, width, height, filter);
        pixels.pixels_mut().for_each(unpremultiply);
        image::DynamicImage::ImageRgba8(pixels)
    } else {
        picture.resize_exact(width, height, filter)
    };
    let mut out = Vec::new();
    match format {
        InlineFormat::Jpeg => picture
            .to_rgb8()
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut out,
                CANVAS_JPEG_QUALITY,
            ))
            .ok()?,
        InlineFormat::Webp => picture
            .to_rgba8()
            .write_with_encoder(image::codecs::webp::WebPEncoder::new_lossless(&mut out))
            .ok()?,
        InlineFormat::Png | InlineFormat::Gif => picture
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .ok()?,
    }
    Some(out)
}

/// A canvas blends premultiplied pixels, so a transparent pixel adds no colour of its own.
fn premultiply(pixel: &mut image::Rgba<u8>) {
    let alpha = u32::from(pixel[3]);
    for channel in &mut pixel.0[..3] {
        *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
    }
}

fn unpremultiply(pixel: &mut image::Rgba<u8>) {
    let alpha = u32::from(pixel[3]);
    for channel in &mut pixel.0[..3] {
        *channel = match alpha {
            0 => 0,
            _ => ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8,
        };
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PasteAction {
    Text,
    Files(Vec<PathBuf>),
    Image(Image),
}

pub fn prepare_fetched_image(
    bytes: Vec<u8>,
    destination: Destination,
) -> Result<LoadedFile, String> {
    let format = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => ImageFormat::Png,
        Ok(image::ImageFormat::Jpeg) => ImageFormat::Jpeg,
        Ok(image::ImageFormat::Gif) => ImageFormat::Gif,
        Ok(image::ImageFormat::WebP) => ImageFormat::Webp,
        Ok(image::ImageFormat::Bmp) => ImageFormat::Bmp,
        _ => {
            return Err(tr_with(
                "attachments.read_failed",
                &[("name", &pasted_image_name())],
            ));
        }
    };
    prepare_pasted_image(Image::from_bytes(format, bytes), destination)
}

/// Keep Office text and tables when accompanied by a bitmap preview. A URL alone can
/// accompany a copied picture, in which case the clipboard bitmap is the picture to paste.
pub fn paste_action(item: &ClipboardItem) -> PasteAction {
    let mut pasted = None;
    for entry in item.entries() {
        match entry {
            ClipboardEntry::ExternalPaths(paths) if !paths.paths().is_empty() => {
                return PasteAction::Files(paths.paths().to_vec());
            }
            ClipboardEntry::Image(found)
                if pasted.is_none() && found.format != ImageFormat::Svg =>
            {
                pasted = Some(found.clone());
            }
            _ => {}
        }
    }
    let has_text = item.text().is_some_and(|text| {
        let text = text.trim();
        !text.is_empty()
            && (text.contains(char::is_whitespace)
                || !url::Url::parse(text).is_ok_and(|url| matches!(url.scheme(), "http" | "https")))
    });
    match pasted {
        Some(image) if !has_text => PasteAction::Image(image),
        _ => PasteAction::Text,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Muted,
    Danger,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipState {
    pub subtitle: String,
    pub tone: Tone,
    pub progress: Option<u8>,
    pub failed: bool,
}

pub fn chip_state(item: &TrayItem) -> ChipState {
    let size = if item.size == 0 {
        kind_description(FileKind::from_name(&item.name))
    } else {
        format::file_size_label(item.size)
    };
    let muted = |subtitle: String| ChipState {
        subtitle,
        tone: Tone::Muted,
        progress: None,
        failed: false,
    };
    match &item.kind {
        ItemKind::Reading => muted(tr("attachments.reading")),
        ItemKind::Image { .. } | ItemKind::Remote(_) => muted(size),
        ItemKind::File {
            upload,
            sent_as_file,
            ..
        } => match upload {
            UploadState::Uploading(percent) => ChipState {
                progress: Some(*percent),
                ..muted(tr_with(
                    "attachments.uploading",
                    &[("percent", &percent.to_string())],
                ))
            },
            UploadState::Sharing(_) => ChipState {
                progress: Some(100),
                ..muted(tr_with("attachments.uploading", &[("percent", "100")]))
            },
            UploadState::Done(_) if *sent_as_file => {
                muted(tr_with("attachments.sent_as_file", &[("size", &size)]))
            }
            UploadState::Done(_) => muted(size),
            UploadState::Failed => ChipState {
                tone: Tone::Danger,
                failed: true,
                ..muted(tr("attachments.upload_failed"))
            },
            UploadState::ShareFailed(_) => ChipState {
                tone: Tone::Danger,
                failed: true,
                ..muted(tr("attachments.share_failed"))
            },
        },
    }
}

type ItemAction<T> = fn(&mut T, u64, &mut Window, &mut Context<T>);
pub type AccessAction<T> = fn(&mut T, u64, ShareRole, &mut Context<T>);

const ACCESS_ROLES: [(ShareRole, &str, &str); 2] = [
    (
        ShareRole::Read,
        "shared_tab.access_view",
        "composer.link_access.can_view",
    ),
    (
        ShareRole::Write,
        "shared_tab.access_edit",
        "composer.link_access.can_edit",
    ),
];

fn access_button<T: 'static>(
    id: u64,
    current: ShareRole,
    choose: AccessAction<T>,
    cx: &mut Context<T>,
) -> Option<impl IntoElement> {
    let (_, short, full) = ACCESS_ROLES.iter().find(|(role, ..)| *role == current)?;
    let owner = cx.entity().downgrade();
    Some(
        Button::new(ElementId::Name(format!("attachment-access-{id}").into()))
            .debug_selector(|| ATTACHMENT_ACCESS_TAG.into())
            .ghost()
            .h(px(ACCESS_BUTTON_HEIGHT))
            .px(px(4.))
            .text_size(theme::text_caption())
            .label(tr(short))
            .dropdown_caret(true)
            .tooltip(tr(full))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                ACCESS_ROLES.iter().fold(menu, |menu, (role, _, full)| {
                    let (role, owner) = (*role, owner.clone());
                    menu.item(
                        PopupMenuItem::new(tr(full))
                            .checked(role == current)
                            .on_click(move |_, _, cx| {
                                owner
                                    .update(cx, |owner, cx| choose(owner, id, role, cx))
                                    .ok();
                            }),
                    )
                })
            }),
    )
}

fn remove_button<T: 'static>(
    id: u64,
    name: &str,
    remove: ItemAction<T>,
    cx: &mut Context<T>,
) -> Stateful<Div> {
    div()
        .id(ElementId::Name(format!("attachment-remove-{id}").into()))
        .button_named(joined([tr("common.remove"), name.to_owned()]))
        .size(px(CHIP_REMOVE_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .cursor_pointer()
        .hover(|button| button.bg(theme::popup_hover()))
        .child(icon(IconName::Close, 14., theme::text_muted()))
        .on_click(cx.listener(move |this, _, window, cx| remove(this, id, window, cx)))
}

pub fn preview_size(dimensions: Option<(u32, u32)>, available_width: f32) -> (f32, f32) {
    let (width, height) = dimensions
        .filter(|(width, height)| *width > 0 && *height > 0)
        .map_or((PREVIEW_HEIGHT, PREVIEW_HEIGHT), |(width, height)| {
            (width as f32, height as f32)
        });
    let scale = (PREVIEW_HEIGHT / height)
        .min(available_width / width)
        .clamp(0., 1.);
    (
        (width * scale).round().max(1.),
        (height * scale).round().max(1.),
    )
}

pub fn preview_row_height(height: f32) -> f32 {
    height + 2. * PREVIEW_GAP
}

pub fn inline_preview(
    id: u64,
    preview: Option<PreviewImage>,
    available_width: Pixels,
    selected: bool,
    alt: Option<AltButton>,
    remove: ImageAction,
) -> AnyElement {
    let dimensions = preview.as_ref().and_then(PreviewImage::dimensions);
    let (width, height) = preview_size(dimensions, f32::from(available_width));
    let group = SharedString::from(format!("image-preview-{id}"));
    let frame = div()
        .relative()
        .size_full()
        .rounded(px(PREVIEW_RADIUS))
        .overflow_hidden()
        .bg(theme::popup_hover());
    let frame = match preview {
        Some(preview) => {
            let source = match preview {
                PreviewImage::Inline { image, .. } => ImageSource::from(image),
                PreviewImage::Remote(remote) => image_source(&remote.url),
                PreviewImage::Sent { path, .. } => scaled_preview(path),
            };
            frame.child(
                img(source)
                    .size_full()
                    .rounded(px(PREVIEW_RADIUS))
                    .object_fit(ObjectFit::Cover),
            )
        }
        None => frame,
    };
    div()
        .group(group.clone())
        .w(px(width))
        .h(px(preview_row_height(height)))
        .py(px(PREVIEW_GAP))
        .child(
            frame
                .when(selected, |frame| {
                    frame.child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(PREVIEW_RADIUS))
                            .border_2()
                            .border_color(theme::accent()),
                    )
                })
                .children(alt.map(|alt| alt_button(id, alt, group.clone())))
                .child(
                    div()
                        .id(ElementId::Name(format!("image-remove-{id}").into()))
                        .button_named(joined([tr("common.remove"), tr("composer.draft.image")]))
                        .absolute()
                        .top(px(6.))
                        .right(px(6.))
                        .size(px(REMOVE_SIZE))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .bg(black().opacity(0.6))
                        .opacity(0.)
                        .group_hover(group, |button| button.opacity(1.))
                        .hover(|button| button.bg(black().opacity(0.85)))
                        .child(icon(IconName::Close, 10., white()))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_press(move |_, window, cx| remove(window, cx)),
                ),
        )
        .into_any_element()
}

fn alt_button(id: u64, alt: AltButton, group: SharedString) -> Stateful<Div> {
    let AltButton { written, open } = alt;
    let label = if written {
        "composer.alt.edit"
    } else {
        "composer.alt.title"
    };
    div()
        .id(ElementId::Name(format!("image-alt-{id}").into()))
        .button_named(tr(label))
        .debug_selector(|| "composer/image-alt".into())
        .absolute()
        .bottom(px(6.))
        .left(px(6.))
        .h(px(REMOVE_SIZE))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded_full()
        .cursor_pointer()
        .bg(black().opacity(0.6))
        .text_size(theme::text_small())
        .text_color(white())
        .when(!written, |button| {
            button
                .opacity(0.)
                .group_hover(group, |button| button.opacity(1.))
        })
        .hover(|button| button.bg(black().opacity(0.85)))
        .child(if written { "Alt \u{2713}" } else { "Alt" })
        .tooltip(move |window, cx| Tooltip::new(tr(label)).build(window, cx))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_press(move |_, window, cx| open(window, cx))
}

fn chip<T: 'static>(
    item: &TrayItem,
    remove: ItemAction<T>,
    retry: ItemAction<T>,
    choose_access: Option<AccessAction<T>>,
    cx: &mut Context<T>,
) -> AnyElement {
    let state = chip_state(item);
    let id = item.id;
    let access = choose_access
        .zip(item.access())
        .and_then(|(choose, (role, _))| access_button(id, role, choose, cx));
    // The percent of an upload would be said all the time.
    let subtitle = match state.failed {
        true => read_news("attachment-problem", state.subtitle),
        false => read_text("attachment-state", state.subtitle),
    };
    let subtitle_color = match state.tone {
        Tone::Muted => theme::text_muted(),
        Tone::Danger => theme::red(),
    };
    h_flex()
        .id(ElementId::Name(format!("attachment-{id}").into()))
        .relative()
        .w(px(CHIP_WIDTH))
        .h(px(CHIP_HEIGHT))
        .flex_none()
        .gap(px(12.))
        .px(px(12.))
        .items_center()
        .rounded(px(10.))
        .overflow_hidden()
        .bg(theme::popup_hover())
        .border_1()
        .border_color(if state.failed {
            theme::red()
        } else {
            transparent_black()
        })
        .child(file_badge(FileKind::from_name(&item.name), CHIP_BADGE_SIZE))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    read_text("attachment-name", item.name.to_string())
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(theme::text()),
                )
                .child(
                    h_flex()
                        .gap(px(4.))
                        .child(
                            subtitle
                                .min_w_0()
                                .truncate()
                                .text_size(theme::text_caption())
                                .text_color(subtitle_color),
                        )
                        .children(access),
                ),
        )
        .when(state.failed, |chip| {
            chip.child(
                div()
                    .id(ElementId::Name(format!("attachment-retry-{id}").into()))
                    .button_named(joined([tr("common.retry"), item.name.to_string()]))
                    .flex_none()
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::accent_text())
                    .cursor_pointer()
                    .hover(|button| button.underline())
                    .child(tr("common.retry"))
                    .on_click(cx.listener(move |this, _, window, cx| retry(this, id, window, cx))),
            )
        })
        .child(remove_button(id, &item.name, remove, cx))
        .when_some(state.progress, |chip, percent| {
            chip.child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .h(px(PROGRESS_HEIGHT))
                    .w(relative(f32::from(percent) / 100.))
                    .bg(theme::accent()),
            )
        })
        .into_any_element()
}

pub fn render_tray<T: 'static>(
    tray: &AttachmentTray,
    remove: ItemAction<T>,
    retry: ItemAction<T>,
    choose_access: Option<AccessAction<T>>,
    cx: &mut Context<T>,
) -> Option<Div> {
    if !tray.has_chips() {
        return None;
    }
    let elements: Vec<AnyElement> = tray
        .items()
        .iter()
        .filter(|item| !item.kind.is_object())
        .map(|item| chip(item, remove, retry, choose_access, cx))
        .collect();
    Some(
        h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(TRAY_GAP))
            .px(px(8.))
            .pt(px(8.))
            .pb(px(2.))
            .children(elements),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn add_channel(store: &store::Store, channel_id: &str) {
    let team = store::TeamRecord {
        id: "team-1".into(),
        name: "Team".into(),
    };
    store.upsert_teams(&[team]).unwrap();
    store
        .upsert_channels(&[store::ChannelRecord {
            id: channel_id.into(),
            team_id: "team-1".into(),
            name: "General".into(),
            membership_type: None,
            last_message_at: None,
            unread: false,
        }])
        .unwrap();
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::PathBuf;

    use super::JobKind;
    use gpui_kit::{ClipboardEntry, ClipboardItem, ExternalPaths, Image, ImageFormat};
    use teams_core::{FileKind, FileReference, ShareRole, UploadedFile};

    use super::{
        AttachmentTray, CHANNEL_INLINE_IMAGE_MAX_BYTES, CHANNEL_INLINE_TOTAL_MAX_BYTES,
        CHAT_INLINE_IMAGE_MAX_BYTES, Classification, Destination, DoneFile, InlineFormat, ItemKind,
        LoadedFile, MAX_ATTACHMENTS, OutgoingImage, PasteAction, PreviewImage, RemoteImage,
        ShareEnd, Tone, UploadResult, add_channel, chip_state, classify, limit_notice,
        paste_action, pasted_image_name, prepare_fetched_image, prepare_pasted_image, preview_size,
        read_attachment, result_of_share, sniff_inline_format, teams_scale,
    };
    use crate::remote_image::RemoteKind;

    const PNG_HEADER: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::new(width, height)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn padded(mut bytes: Vec<u8>, length: u64) -> Vec<u8> {
        bytes.resize(length as usize, 0);
        bytes
    }

    fn reference(name: &str) -> FileReference {
        FileReference {
            attachment_id: format!("id-{name}"),
            content_url: format!("https://files.example/{name}"),
            name: name.to_owned(),
        }
    }

    fn done(name: &str) -> UploadResult {
        UploadResult::Done(DoneFile {
            reference: reference(name),
            uploaded: None,
        })
    }

    fn sample_upload() -> UploadedFile {
        UploadedFile {
            drive_id: "d".into(),
            item_id: "i".into(),
            name: "plan.pdf".into(),
            web_url: "https://x".into(),
            web_dav_url: None,
            etag: "\"{G},1\"".into(),
            home_drive: false,
        }
    }

    fn names(count: usize) -> Vec<String> {
        (0..count)
            .map(|index| format!("file-{index}.pdf"))
            .collect()
    }

    fn loaded_file(name: &str) -> LoadedFile {
        LoadedFile {
            file_name: Some(name.to_owned()),
            ..LoadedFile::new(b"%PDF-1.7".to_vec())
        }
    }

    fn tray_with_file() -> (AttachmentTray, u64) {
        let mut tray = AttachmentTray::default();
        let id = tray.add_pending(&["plan.pdf".to_owned()])[0];
        tray.finish_reading(id, LoadedFile::new(b"%PDF-1.7".to_vec()), Destination::Chat);
        (tray, id)
    }

    #[test]
    fn only_a_file_shared_with_the_chat_can_be_given_to_edit() {
        let shared = |file: UploadedFile, refused: bool| {
            let (mut tray, id) = tray_with_file();
            let done = DoneFile {
                reference: reference("plan.pdf"),
                uploaded: Some(file),
            };
            tray.finish_upload(
                id,
                match refused {
                    true => UploadResult::NotShared(done),
                    false => UploadResult::Done(done),
                },
            );
            (tray, id)
        };
        let (mut tray, id) = shared(sample_upload(), false);
        assert_eq!(tray.outgoing_files()[0].access, Some(ShareRole::Read));
        tray.set_access(id, Some(ShareRole::Write));
        let sent = tray.outgoing_files();
        assert_eq!(sent[0].access, Some(ShareRole::Write));
        let mut restored = AttachmentTray::default();
        restored.restore(&[], &sent);
        assert_eq!(restored.outgoing_files(), sent, "back after a failed send");

        let (tray, _) = shared(sample_upload(), true);
        assert!(tray.items()[0].access().is_none(), "nobody got access");
        let guest = UploadedFile {
            home_drive: true,
            ..sample_upload()
        };
        assert!(shared(guest, false).0.items()[0].access().is_none());
    }

    #[test]
    fn magic_bytes_decide_the_inline_format() {
        assert_eq!(sniff_inline_format(&png(1, 1)), Some(InlineFormat::Png));
        assert_eq!(
            sniff_inline_format(&[0xFF, 0xD8, 0xFF, 0xE0, 0]),
            Some(InlineFormat::Jpeg)
        );
        assert_eq!(sniff_inline_format(b"GIF89a...."), Some(InlineFormat::Gif));
        assert_eq!(
            sniff_inline_format(b"RIFF\x10\0\0\0WEBPVP8 "),
            Some(InlineFormat::Webp)
        );
        assert_eq!(sniff_inline_format(b"BM......"), None);
        assert_eq!(sniff_inline_format(b"%PDF-1.7"), None);
        assert_eq!(sniff_inline_format(&[]), None);
    }

    #[test]
    fn a_chat_with_people_from_another_organization_takes_images_but_no_files() {
        let mut tray = AttachmentTray::default();
        let ids = tray.add_pending(&["plan.pdf".to_owned(), "shot.png".to_owned()]);
        let job = tray.finish_reading(ids[0], loaded_file("plan.pdf"), Destination::ExternalChat);
        assert!(job.is_none());
        assert_eq!(
            tray.notice(),
            Some(crate::i18n::tr("attachments.files_external").as_str())
        );
        tray.finish_reading(
            ids[1],
            LoadedFile::new(png(2, 2)),
            Destination::ExternalChat,
        );
        assert_eq!(tray.items().len(), 1);
        assert!(tray.image(ids[1]).is_some());
    }

    #[test]
    fn small_supported_images_are_inline() {
        for destination in [Destination::Chat, Destination::Channel] {
            assert_eq!(
                classify("shot.png", &png(2, 2), 0, destination),
                Classification::Inline(InlineFormat::Png)
            );
        }
    }

    #[test]
    fn a_chat_keeps_images_inline_up_to_twenty_megabytes_like_teams() {
        let at_limit = padded(PNG_HEADER.to_vec(), CHAT_INLINE_IMAGE_MAX_BYTES);
        let over_limit = padded(PNG_HEADER.to_vec(), CHAT_INLINE_IMAGE_MAX_BYTES + 1);
        for destination in [Destination::Chat, Destination::NewChat] {
            assert_eq!(
                classify(
                    "a.png",
                    &at_limit,
                    10 * CHAT_INLINE_IMAGE_MAX_BYTES,
                    destination
                ),
                Classification::Inline(InlineFormat::Png)
            );
            assert_eq!(
                classify("a.png", &over_limit, 0, destination),
                Classification::File { sent_as_file: true }
            );
        }
    }

    #[test]
    fn the_destination_comes_from_the_conversation() {
        let store = store::Store::open_in_memory().unwrap();
        add_channel(&store, "channel-1");
        assert_eq!(Destination::of(None, &store), Destination::NewChat);
        assert_eq!(Destination::of(Some(""), &store), Destination::NewChat);
        assert_eq!(Destination::of(Some("chat-1"), &store), Destination::Chat);
        assert_eq!(
            Destination::of(Some("channel-1"), &store),
            Destination::Channel
        );
    }

    #[test]
    fn channel_images_over_one_megabyte_become_files() {
        let at_limit = padded(PNG_HEADER.to_vec(), CHANNEL_INLINE_IMAGE_MAX_BYTES);
        let over_limit = padded(PNG_HEADER.to_vec(), CHANNEL_INLINE_IMAGE_MAX_BYTES + 1);
        assert_eq!(
            classify("a.png", &at_limit, 0, Destination::Channel),
            Classification::Inline(InlineFormat::Png)
        );
        assert_eq!(
            classify("a.png", &over_limit, 0, Destination::Channel),
            Classification::File { sent_as_file: true }
        );
    }

    #[test]
    fn the_channel_inline_total_is_capped_and_later_images_become_files() {
        let image = padded(PNG_HEADER.to_vec(), CHANNEL_INLINE_IMAGE_MAX_BYTES);
        let room = CHANNEL_INLINE_TOTAL_MAX_BYTES - CHANNEL_INLINE_IMAGE_MAX_BYTES;
        assert_eq!(
            classify("a.png", &image, room, Destination::Channel),
            Classification::Inline(InlineFormat::Png)
        );
        assert_eq!(
            classify("a.png", &image, room + 1, Destination::Channel),
            Classification::File { sent_as_file: true }
        );
    }

    #[test]
    fn removing_an_inline_image_does_not_reclassify_the_others() {
        let big = || LoadedFile::new(padded(PNG_HEADER.to_vec(), CHANNEL_INLINE_IMAGE_MAX_BYTES));
        let mut tray = AttachmentTray::default();
        let ids = tray.add_pending(&names(4));
        for id in &ids[..3] {
            tray.finish_reading(*id, big(), Destination::Channel);
        }
        let job = tray.finish_reading(ids[3], big(), Destination::Channel);
        assert!(
            job.is_some(),
            "the fourth 1 MiB image exceeds 2.5 MiB inline"
        );
        tray.remove(ids[0]);
        assert!(matches!(tray.items()[2].kind, ItemKind::File { .. }));
    }

    #[test]
    fn a_cloud_file_is_ready_at_once_and_removing_it_deletes_nothing() {
        let mut tray = AttachmentTray::default();
        let id = tray
            .add_cloud_file("plan.pdf".into(), 12, reference("plan.pdf"))
            .unwrap();
        assert!(!tray.blocks_send());
        assert_eq!(tray.outgoing_files()[0].reference, reference("plan.pdf"));
        assert!(tray.retry(id).is_none());
        assert_eq!(tray.remove(id), None);
    }

    #[test]
    fn a_file_of_a_message_on_its_way_is_not_deleted() {
        let done = |uploaded| {
            let reference = FileReference {
                attachment_id: "f1".into(),
                content_url: "https://x".into(),
                name: "plan.pdf".into(),
            };
            UploadResult::Done(DoneFile {
                reference,
                uploaded: Some(uploaded),
            })
        };
        let (mut tray, id) = tray_with_file();
        tray.finish_upload(id, done(sample_upload()));
        let handed_over = tray.hand_over_files();
        assert_eq!(handed_over, [(id, sample_upload())]);
        assert_eq!(tray.clone().clear(), []);
        assert_eq!(tray.clone().remove(id), None);
        assert_eq!(tray.outgoing_files().len(), 1);

        let mut switched = tray.clone();
        switched.clear();
        switched.take_back_files(handed_over.clone());
        assert!(switched.items().is_empty());

        tray.take_back_files(handed_over);
        assert_eq!(tray.remove(id), Some(sample_upload()));
    }

    #[test]
    fn a_failed_share_retries_only_the_share_and_keeps_the_upload() {
        let (mut tray, id) = tray_with_file();
        let uploaded = sample_upload();
        tray.finish_upload(id, UploadResult::ShareFailed(uploaded.clone()));
        let state = chip_state(&tray.items()[0]);
        assert_eq!(state.subtitle, "Sharing failed.");
        assert!(state.failed);
        assert!(tray.blocks_send());
        let job = tray.retry(id).unwrap();
        assert!(matches!(job.kind, JobKind::Share(ref file) if *file == uploaded));
        assert_eq!(tray.clear(), vec![uploaded.clone()]);
        let (mut tray, id) = tray_with_file();
        tray.finish_upload(id, UploadResult::ShareFailed(uploaded.clone()));
        tray.retry(id);
        tray.finish_upload(id, UploadResult::ShareFailed(uploaded.clone()));
        assert_eq!(tray.remove(id), Some(uploaded));
    }

    #[test]
    fn an_item_being_shared_can_be_deleted_by_remove_or_clear() {
        let (mut tray, id) = tray_with_file();
        tray.mark_uploaded(id, sample_upload());
        assert_eq!(chip_state(&tray.items()[0]).subtitle, "Uploading 100 %");
        assert!(tray.blocks_send());
        tray.set_progress(id, 10);
        assert_eq!(chip_state(&tray.items()[0]).progress, Some(100));
        assert_eq!(tray.remove(id), Some(sample_upload()));

        let (mut tray, id) = tray_with_file();
        tray.mark_uploaded(id, sample_upload());
        tray.finish_upload(id, UploadResult::ShareFailed(sample_upload()));
        assert!(chip_state(&tray.items()[0]).failed);
        assert_eq!(tray.keep_images_only(), vec![sample_upload()]);
    }

    #[test]
    fn events_for_a_removed_item_hand_the_upload_back_for_deletion() {
        let (mut tray, id) = tray_with_file();
        tray.remove(id);
        assert_eq!(
            tray.mark_uploaded(id, sample_upload()),
            Some(sample_upload())
        );
        let done = UploadResult::Done(DoneFile {
            reference: reference("plan.pdf"),
            uploaded: Some(sample_upload()),
        });
        assert_eq!(tray.finish_upload(id, done), Some(sample_upload()));
        assert_eq!(
            tray.finish_upload(id, UploadResult::ShareFailed(sample_upload())),
            Some(sample_upload())
        );
        assert_eq!(tray.finish_upload(id, UploadResult::Failed), None);
    }

    #[test]
    fn events_for_a_live_item_are_never_handed_back() {
        let (mut tray, id) = tray_with_file();
        assert_eq!(tray.mark_uploaded(id, sample_upload()), None);
        assert_eq!(tray.finish_upload(id, done("plan.pdf")), None);
        assert_eq!(tray.finish_upload(id, done("plan.pdf")), None);
    }

    #[test]
    fn removing_or_clearing_reports_the_uploads_that_were_never_sent() {
        let (mut tray, id) = tray_with_file();
        tray.finish_upload(
            id,
            UploadResult::Done(DoneFile {
                reference: reference("plan.pdf"),
                uploaded: Some(sample_upload()),
            }),
        );
        assert_eq!(tray.clear(), vec![sample_upload()]);
        let (mut other, other_id) = tray_with_file();
        assert_eq!(other.remove(other_id), None);
    }

    #[test]
    fn other_image_formats_become_files_with_the_note() {
        assert_eq!(
            classify("scan.bmp", b"BM......", 0, Destination::Chat),
            Classification::File { sent_as_file: true }
        );
        assert_eq!(
            classify("photo.HEIC", b"....ftypheic", 0, Destination::Chat),
            Classification::File { sent_as_file: true }
        );
        assert_eq!(
            classify("plan.pdf", b"%PDF-1.7", 0, Destination::Chat),
            Classification::File {
                sent_as_file: false
            }
        );
    }

    #[test]
    fn dimensions_come_from_the_headers() {
        assert_eq!(LoadedFile::new(png(7, 3)).dimensions, Some((7, 3)));
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[10, 0, 20, 0]);
        assert_eq!(LoadedFile::new(gif).dimensions, Some((10, 20)));
        assert_eq!(LoadedFile::new(b"%PDF".to_vec()).dimensions, None);
    }

    #[test]
    fn editing_an_explicit_file_keeps_its_bytes_and_waits_for_upload() {
        let mut tray = AttachmentTray::default();
        let bytes = std::sync::Arc::new(png(8, 8));
        let job = tray
            .add_document("figure.png".into(), bytes.clone())
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&bytes, &job.bytes));
        assert!(tray.blocks_send());
        assert!(tray.image(job.id).is_none());
        tray.finish_upload(job.id, UploadResult::Failed);
        assert!(tray.blocks_send());
        let retry = tray.retry(job.id).unwrap();
        assert_eq!(retry.bytes, bytes);
        tray.finish_upload(job.id, done("figure.png"));
        assert!(!tray.blocks_send());
        assert_eq!(tray.outgoing_files()[0].reference.name, "figure.png");
    }

    #[test]
    fn the_tenth_attachment_fits_and_the_rest_are_dropped() {
        let mut tray = AttachmentTray::default();
        assert_eq!(tray.add_pending(&names(4)).len(), 4);
        let ids = tray.add_pending(&names(9));
        assert_eq!(ids.len(), 6);
        assert_eq!(tray.items().len(), MAX_ATTACHMENTS);
        assert_eq!(
            tray.notice(),
            Some("Up to 10 attachments per message. 3 files were not added.")
        );
    }

    #[test]
    fn one_dropped_file_reads_in_the_singular() {
        assert_eq!(
            limit_notice(1),
            "Up to 10 attachments per message. 1 file was not added."
        );
    }

    #[test]
    fn the_limit_notice_clears_on_the_next_change() {
        let mut tray = AttachmentTray::default();
        let ids = tray.add_pending(&names(12));
        assert!(tray.notice().is_some());
        tray.remove(ids[0]);
        assert_eq!(tray.notice(), None);
        tray.add_pending(&names(3));
        assert!(tray.notice().is_some());
        tray.clear();
        assert_eq!(tray.notice(), None);
    }

    #[test]
    fn a_file_starts_uploading_and_an_image_does_not() {
        let mut tray = AttachmentTray::default();
        let ids = tray.add_pending(&["a.pdf".to_owned(), "b.png".to_owned()]);
        let job = tray.finish_reading(ids[0], LoadedFile::new(b"%PDF".to_vec()), Destination::Chat);
        assert_eq!(job.as_ref().map(|job| job.name.as_str()), Some("a.pdf"));
        assert!(
            tray.finish_reading(ids[1], LoadedFile::new(png(2, 2)), Destination::Chat)
                .is_none()
        );
        assert!(matches!(tray.items()[1].kind, ItemKind::Image { .. }));
        assert!(tray.blocks_send());
    }

    #[test]
    fn a_pasted_name_replaces_the_placeholder() {
        let mut tray = AttachmentTray::default();
        let id = tray.add_pending(&[pasted_image_name()])[0];
        let loaded = LoadedFile {
            file_name: Some("pasted-image.jpg".into()),
            ..LoadedFile::new(vec![0xFF, 0xD8, 0xFF, 0xE0])
        };
        tray.finish_reading(id, loaded, Destination::Chat);
        assert_eq!(tray.items()[0].name, "pasted-image.jpg");
    }

    #[test]
    fn files_are_refused_while_the_chat_does_not_exist() {
        let mut tray = AttachmentTray::default();
        let ids = tray.add_pending(&["a.pdf".to_owned(), "b.png".to_owned()]);
        assert!(
            tray.finish_reading(ids[0], loaded_file("a.pdf"), Destination::NewChat)
                .is_none()
        );
        tray.finish_reading(ids[1], LoadedFile::new(png(2, 2)), Destination::NewChat);
        assert_eq!(tray.items().len(), 1);
        assert_eq!(
            tray.notice(),
            Some(crate::i18n::tr("calls.notice.files_later").as_str())
        );
        assert!(!tray.blocks_send());
    }

    #[test]
    fn upload_progress_then_done_unblocks_sending() {
        let (mut tray, id) = tray_with_file();
        tray.set_progress(id, 42);
        assert_eq!(chip_state(&tray.items()[0]).subtitle, "Uploading 42 %");
        assert_eq!(chip_state(&tray.items()[0]).progress, Some(42));
        assert!(tray.blocks_send());
        tray.finish_upload(id, done("plan.pdf"));
        assert!(!tray.blocks_send());
        assert_eq!(tray.outgoing_files().len(), 1);
        assert_eq!(
            tray.outgoing_files()[0].kind,
            FileKind::from_name("plan.pdf")
        );
    }

    #[test]
    fn progress_after_the_upload_ended_is_ignored() {
        let (mut tray, id) = tray_with_file();
        tray.finish_upload(id, done("plan.pdf"));
        tray.set_progress(id, 10);
        tray.finish_upload(id, UploadResult::Failed);
        assert!(!tray.blocks_send());
    }

    #[test]
    fn only_a_denied_share_sends_the_file_with_the_notice() {
        let uploaded = sample_upload();
        let reference = reference("plan.pdf");
        let denied = result_of_share(uploaded.clone(), reference.clone(), ShareEnd::Denied);
        assert!(matches!(denied, UploadResult::NotShared(_)));
        let failed = result_of_share(uploaded.clone(), reference.clone(), ShareEnd::Failed);
        assert!(matches!(failed, UploadResult::ShareFailed(_)));
        let UploadResult::Done(done) = result_of_share(
            uploaded,
            reference,
            ShareEnd::Linked(Some("https://files.example/share".into())),
        ) else {
            panic!("a sharing link finishes the upload");
        };
        assert_eq!(done.reference.content_url, "https://files.example/share");
    }

    #[test]
    fn a_file_that_could_not_be_shared_still_goes_out_with_a_notice() {
        let (mut tray, id) = tray_with_file();
        let UploadResult::Done(done) = done("plan.pdf") else {
            unreachable!()
        };
        tray.finish_upload(id, UploadResult::NotShared(done));
        assert!(!tray.blocks_send());
        assert_eq!(tray.outgoing_files().len(), 1);
        assert_eq!(
            tray.notice(),
            Some(crate::i18n::tr("attachments.not_shared").as_str())
        );
    }

    #[test]
    fn a_failed_upload_blocks_sending_until_it_is_retried_or_removed() {
        let (mut tray, id) = tray_with_file();
        tray.finish_upload(id, UploadResult::Failed);
        let state = chip_state(&tray.items()[0]);
        assert_eq!(state.subtitle, "Upload failed.");
        assert_eq!(state.tone, Tone::Danger);
        assert!(state.failed);
        assert!(tray.blocks_send());
        assert!(tray.outgoing_files().is_empty());

        let job = tray.retry(id).expect("failed uploads can be retried");
        assert_eq!(job.name, "plan.pdf");
        assert_eq!(chip_state(&tray.items()[0]).subtitle, "Uploading 0 %");
        assert!(tray.retry(id).is_none());

        tray.finish_upload(id, UploadResult::Failed);
        tray.remove(id);
        assert!(!tray.blocks_send());
    }

    #[test]
    fn a_result_for_a_removed_item_is_dropped() {
        let (mut tray, id) = tray_with_file();
        tray.remove(id);
        tray.finish_upload(id, done("plan.pdf"));
        assert!(tray.items().is_empty());
    }

    #[test]
    fn done_chips_show_the_size_and_the_file_note() {
        let mut tray = AttachmentTray::default();
        let id = tray.add_pending(&["scan.bmp".to_owned()])[0];
        tray.finish_reading(id, LoadedFile::new(b"BM....".to_vec()), Destination::Chat);
        tray.finish_upload(id, done("scan.bmp"));
        assert_eq!(chip_state(&tray.items()[0]).subtitle, "6 B, sent as file");
        let (mut other, other_id) = tray_with_file();
        other.finish_upload(other_id, done("plan.pdf"));
        assert_eq!(chip_state(&other.items()[0]).subtitle, "8 B");
    }

    #[test]
    fn restore_brings_back_images_and_uploaded_files() {
        let mut source = AttachmentTray::default();
        let ids = source.add_pending(&["a.png".to_owned(), "b.pdf".to_owned()]);
        source.finish_reading(ids[0], LoadedFile::new(png(4, 2)), Destination::Chat);
        source.finish_reading(ids[1], LoadedFile::new(b"%PDF".to_vec()), Destination::Chat);
        source.finish_upload(ids[1], done("b.pdf"));
        let (images, files) = (source.images_in(&ids[..1]), source.outgoing_files());

        let mut restored = AttachmentTray::default();
        let image_ids = restored.restore(&images, &files);
        assert_eq!(image_ids.len(), 1);
        assert_eq!(restored.images_in(&image_ids), images);
        assert_eq!(restored.outgoing_files(), files);
        assert!(!restored.blocks_send());
    }

    fn gif(title: &str) -> RemoteImage {
        RemoteImage {
            kind: RemoteKind::Gif,
            url: "https://media0.giphy.com/media/a/giphy.gif".into(),
            title: title.into(),
            width: 200,
            height: 100,
        }
    }

    #[test]
    fn a_picture_keeps_its_alt_text_when_the_draft_comes_back() {
        let mut tray = AttachmentTray::default();
        let picture = OutgoingImage::Inline(super::InlineImage {
            name: "van.png".into(),
            image: std::sync::Arc::new(gpui_kit::Image::from_bytes(
                gpui_kit::ImageFormat::Png,
                png(4, 4),
            )),
            dimensions: Some((4, 4)),
            alt: None,
        });
        let ids = tray.restore(&[picture], &[]);
        tray.set_alt(ids[0], Some("A red van".into()));
        let images = tray.images_in(&ids);
        let mut later = AttachmentTray::default();
        let ids = later.restore(&images, &[]);
        assert_eq!(later.alt(ids[0]), Some("A red van"));
        later.set_alt(ids[0], Some("  ".into()));
        assert_eq!(later.alt(ids[0]), None);
    }

    #[test]
    fn a_remote_image_is_an_object_without_a_chip_and_never_blocks_sending() {
        let mut tray = AttachmentTray::default();
        let id = tray.add_remote(gif("Wave")).unwrap();
        assert!(!tray.has_chips());
        assert!(!tray.blocks_send());
        assert!(matches!(tray.image(id), Some(PreviewImage::Remote(_))));
        let images = tray.images_in(&[id]);
        assert_eq!(images, vec![OutgoingImage::Remote(gif("Wave"))]);
        let mut restored = AttachmentTray::default();
        let ids = restored.restore(&images, &[]);
        assert_eq!(restored.images_in(&ids), images);
        assert_eq!(tray.keep_images_only(), Vec::new());
        assert_eq!(tray.items().len(), 1);
    }

    #[test]
    fn a_full_tray_refuses_another_remote_image() {
        let mut tray = AttachmentTray::default();
        for _ in 0..MAX_ATTACHMENTS {
            assert!(tray.add_remote(gif("Wave")).is_some());
        }
        assert!(tray.add_remote(gif("Wave")).is_none());
        assert!(tray.notice().is_some());
    }

    #[test]
    fn images_come_back_in_the_order_asked_for_and_only_when_known() {
        let mut tray = AttachmentTray::default();
        let ids = tray.add_pending(&["a.png".to_owned(), "b.png".to_owned()]);
        tray.finish_reading(ids[0], LoadedFile::new(png(2, 2)), Destination::Chat);
        tray.finish_reading(ids[1], LoadedFile::new(png(4, 4)), Destination::Chat);
        let images = tray.images_in(&[ids[1], 99, ids[0]]);
        assert_eq!(images.len(), 2);
        let dimensions: Vec<_> = images
            .iter()
            .map(|image| match image {
                OutgoingImage::Inline(inline) => inline.dimensions,
                OutgoingImage::Remote(_) => None,
            })
            .collect();
        assert_eq!(dimensions, [Some((4, 4)), Some((2, 2))]);
        assert!(!tray.has_chips());
        tray.discard_images_except(&[ids[1]]);
        assert_eq!(tray.items().len(), 1);
        assert!(tray.image(ids[1]).is_some());
        assert!(tray.image(ids[0]).is_none());
    }

    #[test]
    fn previews_are_at_most_120_high_and_fit_the_row() {
        assert_eq!(preview_size(Some((400, 300)), 800.), (160., 120.));
        assert_eq!(preview_size(Some((40, 30)), 800.), (40., 30.));
        assert_eq!(preview_size(Some((1000, 100)), 250.), (250., 25.));
        assert_eq!(preview_size(None, 800.), (120., 120.));
        assert_eq!(preview_size(Some((400, 300)), 0.), (1., 1.));
    }

    #[test]
    fn switching_chats_for_a_draft_keeps_only_images() {
        let mut tray = AttachmentTray::default();
        let ids = tray.add_pending(&["a.png".to_owned(), "b.pdf".to_owned()]);
        tray.finish_reading(ids[0], LoadedFile::new(png(2, 2)), Destination::Chat);
        tray.finish_reading(ids[1], LoadedFile::new(b"%PDF".to_vec()), Destination::Chat);
        tray.keep_images_only();
        assert_eq!(tray.items().len(), 1);
        assert!(matches!(tray.items()[0].kind, ItemKind::Image { .. }));
    }

    #[test]
    fn a_failed_read_removes_the_item_and_says_why() {
        let mut tray = AttachmentTray::default();
        let id = tray.add_pending(&["gone.txt".to_owned()])[0];
        tray.fail_reading(id, "Could not read gone.txt.".to_owned());
        assert!(tray.items().is_empty());
        assert_eq!(tray.notice(), Some("Could not read gone.txt."));
    }

    #[test]
    fn reading_items_block_sending() {
        let mut tray = AttachmentTray::default();
        tray.add_pending(&["a.pdf".to_owned()]);
        assert!(tray.blocks_send());
        assert_eq!(chip_state(&tray.items()[0]).subtitle, "Reading ...");
    }

    #[test]
    fn files_are_read_from_disk_with_their_limits() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        let empty = directory.path().join("empty.txt");
        std::fs::write(&empty, b"").unwrap();

        assert_eq!(read_attachment(&file).unwrap().bytes, b"hello");
        assert_eq!(read_attachment(&empty).unwrap_err(), "empty.txt is empty.");
        assert!(
            read_attachment(directory.path())
                .unwrap_err()
                .ends_with('.')
        );
        assert_eq!(
            read_attachment(&directory.path().join("missing.txt")).unwrap_err(),
            "Could not read missing.txt."
        );
    }

    fn clipboard(entries: Vec<ClipboardEntry>) -> ClipboardItem {
        ClipboardItem { entries }
    }

    fn pasted_png() -> Image {
        Image::from_bytes(ImageFormat::Png, png(2, 2))
    }

    #[test]
    fn pasting_an_image_alone_adds_an_image() {
        let item = clipboard(vec![ClipboardEntry::Image(pasted_png())]);
        assert_eq!(paste_action(&item), PasteAction::Image(pasted_png()));
    }

    #[test]
    fn pasting_copied_files_adds_those_files() {
        let paths = ExternalPaths(vec![PathBuf::from("/a/b.pdf")].into_iter().collect());
        let item = clipboard(vec![ClipboardEntry::ExternalPaths(paths)]);
        assert_eq!(
            paste_action(&item),
            PasteAction::Files(vec![PathBuf::from("/a/b.pdf")])
        );
    }

    #[test]
    fn pasting_text_or_text_with_a_bitmap_stays_text() {
        assert_eq!(
            paste_action(&ClipboardItem::new_string("hi".into())),
            PasteAction::Text
        );
        let both = clipboard(vec![
            ClipboardEntry::from("cells".to_owned()),
            ClipboardEntry::Image(pasted_png()),
        ]);
        assert_eq!(paste_action(&both), PasteAction::Text);
        assert_eq!(paste_action(&clipboard(Vec::new())), PasteAction::Text);
    }

    #[test]
    fn a_pasted_bitmap_becomes_a_png() {
        let mut bmp = Vec::new();
        image::RgbaImage::new(3, 2)
            .write_to(&mut Cursor::new(&mut bmp), image::ImageFormat::Bmp)
            .unwrap();
        let loaded =
            prepare_pasted_image(Image::from_bytes(ImageFormat::Bmp, bmp), Destination::Chat)
                .unwrap();
        assert_eq!(sniff_inline_format(&loaded.bytes), Some(InlineFormat::Png));
        assert_eq!(loaded.dimensions, Some((3, 2)));
        assert_eq!(loaded.file_name.as_deref(), Some("pasted-image.png"));
    }

    #[test]
    fn a_pasted_png_keeps_its_bytes() {
        let loaded = prepare_pasted_image(pasted_png(), Destination::Chat).unwrap();
        assert_eq!(loaded.bytes, png(2, 2));
        assert_eq!(loaded.file_name.as_deref(), Some("pasted-image.png"));
    }

    #[test]
    fn a_pasted_image_longer_than_ten_thousand_pixels_shrinks_like_teams() {
        let pasted = Image::from_bytes(ImageFormat::Png, png(30, 12_000));
        let loaded = prepare_pasted_image(pasted, Destination::Chat).unwrap();
        assert_eq!(sniff_inline_format(&loaded.bytes), Some(InlineFormat::Png));
        assert_eq!(loaded.dimensions, Some((25, 10_000)));
    }

    #[test]
    fn a_picture_pasted_in_a_channel_stays_as_pasted() {
        let bytes = png(30, 12_000);
        let pasted = Image::from_bytes(ImageFormat::Png, bytes.clone());
        let loaded = prepare_pasted_image(pasted, Destination::Channel).unwrap();
        assert_eq!(loaded.bytes, bytes);
    }

    #[test]
    fn a_picture_from_pasted_content_shrinks_in_a_chat_and_not_in_a_channel() {
        let bytes = png(30, 12_000);
        let chat = prepare_fetched_image(bytes.clone(), Destination::Chat).unwrap();
        assert_eq!(chat.dimensions, Some((25, 10_000)));
        let channel = prepare_fetched_image(bytes.clone(), Destination::Channel).unwrap();
        assert_eq!(channel.bytes, bytes);
    }

    #[test]
    fn a_shrunk_picture_on_a_transparent_background_gets_no_dark_edge() {
        let picture = image::RgbaImage::from_fn(20_001, 1, |x, _| {
            if x < 10_000 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([255, 255, 255, 255])
            }
        });
        let mut bytes = Vec::new();
        picture
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        let loaded = prepare_pasted_image(
            Image::from_bytes(ImageFormat::Png, bytes),
            Destination::Chat,
        )
        .unwrap();
        let shrunk = image::load_from_memory(&loaded.bytes).unwrap().to_rgba8();
        assert_eq!(shrunk.dimensions(), (10_000, 1));
        let dark = shrunk.pixels().find(|pixel| pixel[3] > 0 && pixel[0] < 255);
        assert_eq!(dark, None);
    }

    #[test]
    fn a_wide_picture_that_would_grow_past_the_inline_limit_is_kept_as_pasted() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let pixels = image::RgbImage::from_fn(10_001, 1_500, |_, _| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let [r, g, b, ..] = state.to_le_bytes();
            image::Rgb([r, g, b])
        });
        let mut bytes = Vec::new();
        pixels
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut bytes, 30,
            ))
            .unwrap();
        assert!(bytes.len() as u64 <= CHAT_INLINE_IMAGE_MAX_BYTES);
        let pasted = Image::from_bytes(ImageFormat::Jpeg, bytes.clone());
        let loaded = prepare_pasted_image(pasted, Destination::Chat).unwrap();
        assert_eq!(loaded.bytes, bytes);
    }

    fn incompressible_png(side: u32) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let pixels = image::RgbImage::from_fn(side, side, |_, _| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let [r, g, b, ..] = state.to_le_bytes();
            image::Rgb([r, g, b])
        });
        let mut bytes = Vec::new();
        pixels
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn a_pasted_screenshot_over_twenty_megabytes_shrinks_like_teams_and_stays_inline() {
        let bytes = incompressible_png(2_700);
        let size = bytes.len() as f64;
        assert!(size > CHAT_INLINE_IMAGE_MAX_BYTES as f64);
        let side = (2_700. * (12. * 1024. * 1024. / size).sqrt()) as u32;
        let loaded = prepare_pasted_image(
            Image::from_bytes(ImageFormat::Png, bytes),
            Destination::Chat,
        )
        .unwrap();
        assert_eq!(loaded.dimensions, Some((side, side)));
        assert_eq!(
            classify("pasted-image.png", &loaded.bytes, 0, Destination::Chat),
            Classification::Inline(InlineFormat::Png)
        );
    }

    #[test]
    fn a_large_jpeg_shrinks_only_a_little_like_teams() {
        const MIB: u64 = 1024 * 1024;
        let jpeg = |size| teams_scale(4_000, 3_000, size, InlineFormat::Jpeg);
        assert_eq!(jpeg(20 * MIB), 1.);
        assert_eq!(jpeg(25 * MIB), 0.8);
        assert!((jpeg(40 * MIB) - 0.95).abs() < 1e-12);
        assert_eq!(teams_scale(1, 20_000, 0, InlineFormat::Png), 0.5);
    }
}

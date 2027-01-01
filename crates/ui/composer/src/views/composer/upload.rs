use super::*;

use super::DEMO_FAILURE_STEP;
use super::DEMO_UPLOAD_STEP;
use super::DEMO_UPLOAD_STEPS;
use super::IMAGE_TOKEN_PREFIX;
use super::UploadEvent;
use super::UploadHandle;

use super::super::attachment_tray::{
    AttachmentTray, Destination, DoneFile, JobKind, LoadedFile, MAX_ATTACHMENTS, PasteAction,
    UploadJob, UploadResult, discard_uploaded, names_of, paste_action, pasted_image_name,
    prepare_fetched_image, prepare_pasted_image, read_attachment,
};
use crate::outgoing::OutgoingFile;
use crate::remote_image::RemoteImage;
use crate::runtime;
use gpui_kit::component::input::InlineToken;
use std::ops::Range;
use std::path::PathBuf;
use teams_core::{
    Edit, FileKind, FileReference, OBJECT_MARK, PastedHtml, TABLE_MARK, UploadedFile,
    data_url_image, has_markdown,
};

pub(super) fn done_personal_file(file: chatsvc::personal::PersonalFile) -> UploadResult {
    UploadResult::Done(DoneFile {
        reference: FileReference {
            attachment_id: file.unique_id,
            content_url: file.url.clone(),
            name: file.name.clone(),
        },
        uploaded: Some(UploadedFile {
            drive_id: file.drive_id,
            item_id: file.item_id,
            name: file.name,
            web_url: file.url,
            web_dav_url: None,
            etag: String::new(),
            home_drive: false,
        }),
    })
}

#[cfg(not(test))]
fn clipboard_html() -> Option<String> {
    arboard::Clipboard::new().ok()?.get().html().ok()
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_CLIPBOARD_HTML: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    /// The ids of the files that were deleted from Teams.
    pub(super) static TEST_DISCARDED: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

use crate::i18n::{tr, tr_with};
#[cfg(test)]
use arboard as _;

#[cfg(test)]
fn clipboard_html() -> Option<String> {
    TEST_CLIPBOARD_HTML.with(|html| html.borrow().clone())
}

pub(super) fn image_token(id: u64) -> InlineToken {
    InlineToken::new(format!("{IMAGE_TOKEN_PREFIX}{id}"), OBJECT_MARK.to_string()).block()
}

pub(super) fn image_id(token: &InlineToken) -> Option<u64> {
    token.id().strip_prefix(IMAGE_TOKEN_PREFIX)?.parse().ok()
}

impl Composer {
    pub fn carry_images_into(&mut self, conversation_id: String) {
        self.carry_images_into = Some(conversation_id);
    }
    pub(super) fn discard_uploaded(&self, mut files: Vec<UploadedFile>, cx: &App) {
        let state = self.app.read(cx);
        // An edit that went on in another box may have been sent with its files.
        let gone_on = (self.failed_edit.as_ref())
            .filter(|(number, _)| !state.failed_edits.is_current(*number))
            .map_or(&[][..], |(_, edit)| &edit.files);
        files.retain(|file| {
            !state.failed_edits.holds_file(&file.item_id)
                && !(gone_on.iter().filter_map(|known| known.uploaded.as_ref()))
                    .any(|known| known.item_id == file.item_id)
        });
        #[cfg(test)]
        TEST_DISCARDED
            .with(|ids| (ids.borrow_mut()).extend(files.iter().map(|file| file.item_id.clone())));
        discard_uploaded(state.engine.clone(), state.personal_session.clone(), files);
    }
    pub(super) fn live_image_ids(&self, cx: &App) -> Vec<u64> {
        self.input
            .read(cx)
            .tokens()
            .iter()
            .filter_map(|span| image_id(span.token()))
            .filter(|id| self.tray.image(*id).is_some())
            .collect()
    }
    pub(super) fn image_token_range(&self, id: u64, cx: &App) -> Option<Range<usize>> {
        self.input
            .read(cx)
            .tokens()
            .iter()
            .find(|span| image_id(span.token()) == Some(id))
            .map(|span| span.range())
    }
    pub(super) fn remove_orphan_image_tokens(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edits: Vec<Edit> = self
            .input
            .read(cx)
            .tokens()
            .iter()
            .filter(|span| image_id(span.token()).is_some_and(|id| self.tray.image(id).is_none()))
            .map(|span| (span.range(), String::new()))
            .collect();
        if !edits.is_empty() {
            self.input
                .update(cx, |state, cx| state.apply_edits(&edits, window, cx));
        }
    }
    pub(super) fn remove_image_token(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(range) = self.image_token_range(id, cx) else {
            return;
        };
        self.input.update(cx, |state, cx| {
            state.set_selected_range(range, cx);
            state.replace("", window, cx);
        });
    }
    pub(super) fn insert_image_token(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.input.read(cx);
        let value = state.value().to_string();
        let selection = state.selected_range();
        let mut offset = self
            .pending_anchors
            .remove(&id)
            .unwrap_or(selection.end)
            .min(value.len());
        while !value.is_char_boundary(offset) {
            offset -= 1;
        }
        if value == self.draft.text() && self.draft.in_code(offset) {
            offset = value.len();
        }
        if let Some(span) = state
            .tokens()
            .iter()
            .find(|span| span.range().start < offset && offset < span.range().end)
        {
            offset = span.range().end;
        }
        let length = OBJECT_MARK.len_utf8();
        let after = |position: usize| {
            if position >= offset {
                position + length
            } else {
                position
            }
        };
        let inserted = self.input.update(cx, |state, cx| {
            let inserted = state
                .replace_range_with_token(offset..offset, image_token(id), window, cx)
                .is_ok();
            if inserted {
                state.set_selected_range(after(selection.start)..after(selection.end), cx);
            }
            inserted
        });
        if !inserted {
            return;
        }
        for (other, anchor) in self.pending_anchors.iter_mut() {
            if *anchor > offset || (*anchor == offset && *other > id) {
                *anchor += length;
            }
        }
        self.previous_value = self.input.read(cx).value().to_string();
    }
    pub(super) fn destination(&self, cx: &App) -> Destination {
        match Destination::of(self.conversation_id.as_deref(), &self.app.read(cx).store) {
            Destination::Chat if self.files_refused(cx) => Destination::ExternalChat,
            destination => destination,
        }
    }
    pub(super) fn files_refused(&self, cx: &App) -> bool {
        self.conversation_id
            .as_deref()
            .is_some_and(|chat_id| self.app.read(cx).chat_has_external_member(chat_id))
    }
    /// A scheduled message and a message of a personal account keep the attachments they have.
    pub(super) fn can_add_attachments(&self, cx: &App) -> bool {
        self.editing.as_ref().is_none_or(|edit| {
            let state = self.app.read(cx);
            edit.scheduled.is_none() && (state.mode.demo || state.engine.is_some())
        })
    }

    /// The files of a sent message as chips for its edit. Where the box takes no files they stay
    /// with the message and are not shown.
    pub fn files_of_edit(&self, files: &[FileReference], cx: &App) -> Vec<OutgoingFile> {
        let state = self.app.read(cx);
        if self.files_refused(cx) || !(state.mode.demo || state.engine.is_some()) {
            return Vec::new();
        }
        let chips = files.iter().map(|file| OutgoingFile {
            name: file.name.clone(),
            size: 0,
            kind: FileKind::from_name(&file.name),
            reference: file.clone(),
            uploaded: None,
            access: None,
        });
        chips.collect()
    }

    /// The attachments of the draft wait while a sent message is edited.
    pub(super) fn begin_edit_tray(&mut self) {
        if self.tray_before_edit.is_none() {
            let edit_tray = AttachmentTray::after(&self.tray);
            self.tray_before_edit = Some(std::mem::replace(&mut self.tray, edit_tray));
        }
    }

    pub(super) fn clear_edit_tray(&mut self, sent: bool, cx: &App) {
        if self.tray_before_edit.is_none() {
            return;
        }
        for item in self.tray.items() {
            if let Some(handle) = self.uploads.remove(&item.id) {
                handle.cancel();
            }
        }
        let dropped = self.tray.clear();
        if !sent {
            self.discard_uploaded(dropped, cx);
        }
    }

    pub(super) fn end_edit_tray(&mut self, sent: bool, cx: &App) {
        self.clear_edit_tray(sent, cx);
        if let Some(mut tray) = self.tray_before_edit.take() {
            tray.resume_after(&self.tray);
            self.tray = tray;
        }
    }

    /// The attachments of the chat's own draft, also while a message is edited.
    pub(super) fn draft_tray(&mut self) -> &mut AttachmentTray {
        self.tray_before_edit.as_mut().unwrap_or(&mut self.tray)
    }

    fn tray_of(&mut self, id: u64) -> &mut AttachmentTray {
        self.tray_before_edit
            .as_mut()
            .filter(|tray| tray.holds(id))
            .unwrap_or(&mut self.tray)
    }

    pub(super) fn edited_message(&self) -> Option<String> {
        self.editing.as_ref().map(|edit| edit.message_id.clone())
    }

    /// The uploads of files that wait in another chat go on.
    pub(super) fn cancel_uploads(&mut self) {
        let tray = &self.tray;
        for (_, handle) in self.uploads.extract_if(|id, _| !tray.is_put_away(*id)) {
            handle.cancel();
        }
    }
    pub fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_add_attachments(cx) {
            return;
        }
        let edited = self.edited_message();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                this.update_in(cx, |this, window, cx| {
                    if this.edited_message() == edited {
                        this.add_paths(paths, window, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }
    pub fn add_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_add_attachments(cx) || paths.is_empty() {
            return;
        }
        let ids = self.add_pending(&names_of(&paths), cx);
        for (id, path) in ids.into_iter().zip(paths) {
            cx.spawn_in(window, async move |this, cx| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move { read_attachment(&path) })
                    .await;
                this.update_in(cx, |this, window, cx| {
                    this.finish_reading(id, loaded, window, cx)
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }
    /// Loading a proposal drops the pictures in the tray and keeps its file chips.
    pub fn has_room_for_proposal(&mut self, needed: usize, cx: &mut Context<Self>) -> bool {
        cx.notify();
        self.tray.check_room(needed)
    }
    pub fn add_proposal_files(&mut self, files: &[mcp::ProposalFile], cx: &mut Context<Self>) {
        self.make_room(files.len(), cx);
        for file in files {
            if let Some(job) = self
                .tray
                .add_document(file.name.clone(), file.bytes.clone())
            {
                self.start_upload(job, cx);
            }
        }
    }

    pub(super) fn make_room(&mut self, needed: usize, cx: &App) {
        if self.tray.items().len() + needed > MAX_ATTACHMENTS {
            let referenced: Vec<u64> = self
                .input
                .read(cx)
                .tokens()
                .iter()
                .filter_map(|span| image_id(span.token()))
                .collect();
            self.tray.discard_images_except(&referenced);
        }
    }
    pub(super) fn add_pending(&mut self, names: &[String], cx: &App) -> Vec<u64> {
        self.make_room(names.len(), cx);
        let ids = self.tray.add_pending(names);
        let anchor = self.selection(cx).end;
        self.pending_anchors
            .extend(ids.iter().map(|id| (*id, anchor)));
        ids
    }
    pub(super) fn add_pasted_image(
        &mut self,
        pasted: Image,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.add_pending(&[pasted_image_name()], cx);
        cx.notify();
        let Some(&id) = ids.first() else {
            return;
        };
        let destination = self.destination(cx);
        cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { prepare_pasted_image(pasted, destination) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.finish_reading(id, loaded, window, cx)
            })
            .ok();
        })
        .detach();
    }
    pub fn insert_remote_image(
        &mut self,
        image: RemoteImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.make_room(1, cx);
        if let Some(id) = self.tray.add_remote(image) {
            self.insert_image_token(id, window, cx);
        }
        self.load_missing_pictures(cx);
        self.focus(window, cx);
        cx.notify();
    }
    pub(super) fn paste(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.can_add_attachments(cx) {
            match paste_action(item) {
                PasteAction::Text => {}
                PasteAction::Files(paths) => {
                    self.add_paths(paths, window, cx);
                    return true;
                }
                PasteAction::Image(pasted) => {
                    if let Some(text) = item.text().filter(|text| !text.trim().is_empty()) {
                        if self.draft.in_code(self.selection(cx).start) || self.in_table(window, cx)
                        {
                            return false;
                        }
                        self.paste_rich(text, Some(pasted), window, cx);
                    } else {
                        self.add_pasted_image(pasted, window, cx);
                    }
                    return true;
                }
            }
        }
        let Some(text) = item.text() else {
            self.paste_html_without_text(false, window, cx);
            return true;
        };
        if text.contains([OBJECT_MARK, TABLE_MARK, CUSTOM_EMOJI_MARK]) {
            let cleaned = text.replace([OBJECT_MARK, TABLE_MARK, CUSTOM_EMOJI_MARK], "");
            self.input
                .update(cx, |state, cx| state.replace(cleaned, window, cx));
            return true;
        }
        if self.draft.in_code(self.selection(cx).start) {
            return false;
        }
        if self.paste_link(&text, window, cx) {
            return true;
        }
        if let Some(copied) = Self::copied(item, &text) {
            let selection = self.selection(cx);
            let start = selection.start;
            let cursor = self.draft.paste_lines(selection, &copied.lines);
            let edits = self.draft.take_edits();
            self.apply_to_input(edits, cursor..cursor, window, cx);
            self.place_copied_mentions(start..cursor, copied.mentions, window, cx);
            self.record(StepKind::Other, cx);
            self.schedule_draft_save(cx);
            return true;
        }
        if self.in_table(window, cx) || self.app.read(cx).markdown_mode {
            return false;
        }
        self.paste_rich(text, None, window, cx);
        true
    }

    /// Reads the clipboard's HTML off the UI thread, so gpui can still answer when it owns the
    /// clipboard.
    fn with_clipboard_html(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        paste: impl FnOnce(&mut Self, Option<String>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let earlier = self.paste.take();
        self.paste = Some(cx.spawn_in(window, async move |this, cx| {
            if let Some(earlier) = earlier {
                earlier.await;
            }
            let html = cx
                .background_executor()
                .spawn(async { clipboard_html() })
                .await;
            this.update_in(cx, |this, window, cx| paste(this, html, window, cx))
                .ok();
        }));
    }

    fn paste_rich(
        &mut self,
        text: String,
        image_fallback: Option<Image>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_clipboard_html(window, cx, move |this, html, window, cx| {
            // Keep structured HTML such as a table with a bitmap preview. For
            // image-only HTML, prefer the local clipboard image over its URL.
            let markdown_mode = this.app.read(cx).markdown_mode;
            let can_attach = this.can_add_attachments(cx);
            let pasted = html
                .as_deref()
                .filter(|_| !markdown_mode)
                .and_then(Draft::from_pasted_html)
                .filter(|pasted| (can_attach && image_fallback.is_none()) || pasted.has_text());
            if let Some(pasted) = pasted {
                this.insert_pasted_html(&pasted, window, cx);
                return;
            }
            if can_attach && let Some(image) = image_fallback {
                this.add_pasted_image(image, window, cx);
                return;
            }
            let text = text.replace("\r\n", "\n");
            this.pasted_markdown = (!markdown_mode && has_markdown(&text)).then(|| text.clone());
            this.input
                .update(cx, |state, cx| state.replace(text, window, cx));
        });
    }

    /// Some tools put only HTML on the clipboard, like `Set-Clipboard -AsHtml` in PowerShell.
    pub(super) fn paste_html_without_text(
        &mut self,
        only_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cell = self.focused_cell_input(window, cx);
        self.with_clipboard_html(window, cx, move |this, html, window, cx| {
            let Some(html) = html else {
                return;
            };
            let takes_formatting = !only_text
                && cell.is_none()
                && !this.app.read(cx).markdown_mode
                && !this.draft.in_code(this.selection(cx).start);
            let html = html.replace([OBJECT_MARK, TABLE_MARK, CUSTOM_EMOJI_MARK], "");
            let pasted = takes_formatting
                .then(|| Draft::from_pasted_html(&html))
                .flatten()
                .filter(|pasted| this.can_add_attachments(cx) || pasted.has_text());
            if let Some(pasted) = pasted {
                this.insert_pasted_html(&pasted, window, cx);
                return;
            }
            let text = Draft::pasted_html_text(&html)
                .replace([OBJECT_MARK, TABLE_MARK, CUSTOM_EMOJI_MARK], "");
            if !text.trim().is_empty() {
                this.pasted_markdown = None;
                cell.unwrap_or_else(|| this.input.clone())
                    .update(cx, |state, cx| state.replace(text, window, cx));
            }
        });
    }

    fn insert_pasted_html(
        &mut self,
        pasted: &PastedHtml,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (cursor, images) = self.draft.insert_pasted(self.selection(cx), pasted);
        self.commit(Some(cursor), window, cx);
        if !images.is_empty() {
            self.paste_step = Some(self.history_index);
        }
        self.add_pasted_sources(images, window, cx);
    }

    /// Each image of a rich paste goes in at its place once fetched, then uploads like a pasted
    /// screenshot, as Teams web uploads every pasted image it does not host itself.
    fn add_pasted_sources(
        &mut self,
        images: Vec<(usize, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_add_attachments(cx) || images.is_empty() {
            return;
        }
        self.make_room(images.len(), cx);
        let ids = self
            .tray
            .add_pending(&vec![pasted_image_name(); images.len()]);
        let destination = self.destination(cx);
        let state = self.app.read(cx);
        let engine = state.engine.clone().filter(|_| !state.mode.demo);
        let log = state.diagnostics.clone();
        for (id, (offset, source)) in ids.into_iter().zip(images) {
            self.pending_anchors.insert(id, offset);
            let local = data_url_image(&source);
            let fetched = match (&local, &engine) {
                (None, Some(engine)) => {
                    let engine = engine.clone();
                    Some(runtime::spawn(
                        async move { engine.pasted_image(&source).await },
                    ))
                }
                _ => None,
            };
            let log = log.clone();
            cx.spawn_in(window, async move |this, cx| {
                let bytes = match (local, fetched) {
                    (Some(bytes), _) => Some(bytes),
                    (None, Some(receiver)) => match receiver.await {
                        Ok(Ok(bytes)) => Some(bytes),
                        Ok(Err(error)) => {
                            log.record(format!("attachments: pasted image failed: {error}"));
                            None
                        }
                        Err(_) => None,
                    },
                    (None, None) => None,
                };
                let loaded = match bytes {
                    Some(bytes) => {
                        cx.background_executor()
                            .spawn(async move { prepare_fetched_image(bytes, destination) })
                            .await
                    }
                    None => Err(tr_with(
                        "composer.upload.paste_failed",
                        &[("name", &pasted_image_name())],
                    )),
                };
                this.update_in(cx, |this, window, cx| {
                    this.finish_reading(id, loaded, window, cx)
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn finish_reading(
        &mut self,
        id: u64,
        loaded: Result<LoadedFile, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match loaded {
            Ok(loaded) => {
                let destination = self.destination(cx);
                let job = self.tray_of(id).finish_reading(id, loaded, destination);
                if self.tray_of(id).image(id).is_none() {
                    self.pending_anchors.remove(&id);
                } else if self.tray.holds(id) && self.can_add_attachments(cx) {
                    self.insert_image_token(id, window, cx);
                }
                if let Some(job) = job {
                    self.start_upload(job, cx);
                }
            }
            Err(message) => {
                self.pending_anchors.remove(&id);
                self.tray_of(id).fail_reading(id, message);
            }
        }
        cx.notify();
    }
    pub(super) fn start_upload(&mut self, job: UploadJob, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id.clone().filter(|id| !id.is_empty()) else {
            self.tray_of(job.id)
                .finish_upload(job.id, UploadResult::Failed);
            return;
        };
        let state = self.app.read(cx);
        let (demo, engine, personal) = (
            state.mode.demo,
            state.engine.clone(),
            state.personal_session.clone(),
        );
        if demo {
            self.simulate_upload(job, cx);
            return;
        }
        let Some(engine) = engine else {
            if let Some(session) = personal {
                self.start_personal_upload(session, job, cx);
            } else {
                self.tray_of(job.id)
                    .finish_upload(job.id, UploadResult::Failed);
            }
            cx.notify();
            return;
        };
        let id = job.id;
        let chat = conversation_id.clone();
        let (event_sender, event_receiver) = tokio::sync::mpsc::unbounded_channel::<UploadEvent>();
        let finished_sender = event_sender.clone();
        let log = self.app.read(cx).diagnostics.clone();
        let (_, handle) = runtime::spawn_abortable(async move {
            let result = async {
                let uploaded = match job.kind {
                    JobKind::Upload => {
                        let progress_sender = event_sender.clone();
                        let uploaded = engine
                            .upload_attachment_file(
                                &conversation_id,
                                &job.name,
                                &job.bytes,
                                move |percent| {
                                    let _ = progress_sender.send(UploadEvent::Progress(percent));
                                },
                            )
                            .await;
                        match uploaded {
                            Ok(uploaded) => {
                                let _ = event_sender.send(UploadEvent::Uploaded(uploaded.clone()));
                                uploaded
                            }
                            Err(error) => {
                                log.record(format!("attachments: upload failed: {error}"));
                                return UploadResult::Failed;
                            }
                        }
                    }
                    JobKind::Share(uploaded) => uploaded,
                };
                let Some(reference) = uploaded.reference() else {
                    return UploadResult::Failed;
                };
                let (answer, may_share) = tokio::sync::oneshot::channel();
                let _ = event_sender.send(UploadEvent::MayShare(answer));
                if may_share.await != Ok(true) {
                    return UploadResult::ShareFailed(uploaded);
                }
                let end = match engine.share_attachment(&conversation_id, &uploaded).await {
                    Ok(link) => super::super::attachment_tray::ShareEnd::Linked(link),
                    Err(error) => {
                        log.record(format!("attachments: share failed: {error}"));
                        if matches!(
                            error,
                            teams_core::Error::Graph(graph::Error::SharingDenied(_))
                        ) {
                            super::super::attachment_tray::ShareEnd::Denied
                        } else {
                            super::super::attachment_tray::ShareEnd::Failed
                        }
                    }
                };
                super::super::attachment_tray::result_of_share(uploaded, reference, end)
            }
            .await;
            let _ = finished_sender.send(UploadEvent::Finished(result));
        });
        self.uploads.insert(id, UploadHandle::Network(handle));
        self.follow_upload(id, chat, event_receiver, cx);
    }

    fn follow_upload(
        &self,
        id: u64,
        chat: String,
        mut event_receiver: tokio::sync::mpsc::UnboundedReceiver<UploadEvent>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some(event) = event_receiver.recv().await {
                let updated = this.update(cx, |this, cx| {
                    let orphan = match event {
                        UploadEvent::MayShare(answer) => {
                            let outsider = this.app.read(cx).chat_has_external_member(&chat);
                            let _ = answer.send(!outsider);
                            None
                        }
                        UploadEvent::Progress(percent) => {
                            this.tray_of(id).set_progress(id, percent);
                            None
                        }
                        UploadEvent::Uploaded(uploaded) => {
                            this.tray_of(id).mark_uploaded(id, uploaded)
                        }
                        UploadEvent::Finished(result) => this.finish_upload(id, result),
                    };
                    this.discard_uploaded(orphan.into_iter().collect(), cx);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// The file is shared when the message goes out, so an upload is all there is to do.
    fn start_personal_upload(
        &mut self,
        session: session::Session,
        job: UploadJob,
        cx: &mut Context<Self>,
    ) {
        let id = job.id;
        // Teams lets the people of the chat edit the file and offers nothing else.
        self.tray_of(id).set_access(id, None);
        let (event_sender, event_receiver) = tokio::sync::mpsc::unbounded_channel::<UploadEvent>();
        let log = self.app.read(cx).diagnostics.clone();
        let may_stop = !chatsvc::personal::goes_in_one_request(&job.bytes);
        let (_, handle) = runtime::spawn_abortable(async move {
            let progress = |percent| {
                let _ = event_sender.send(UploadEvent::Progress(percent));
            };
            let result =
                match chatsvc::personal::upload_file(&session, &job.name, &job.bytes, progress)
                    .await
                {
                    Ok(file) => done_personal_file(file),
                    Err(error) => {
                        log.record(format!("attachments: personal upload failed: {error}"));
                        UploadResult::Failed
                    }
                };
            let _ = event_sender.send(UploadEvent::Finished(result));
        });
        // The end of an upload that cannot stop is awaited, so a file nobody wants is deleted.
        if may_stop {
            self.uploads.insert(id, UploadHandle::Network(handle));
        }
        self.follow_upload(id, String::new(), event_receiver, cx);
    }

    pub(super) fn simulate_upload(&mut self, job: UploadJob, cx: &mut Context<Self>) {
        let id = job.id;
        let fails = job.name.to_lowercase().contains("fail") && self.demo_failed.insert(id);
        let task = cx.spawn(async move |this, cx| {
            for step in 1..=DEMO_UPLOAD_STEPS {
                cx.background_executor().timer(DEMO_UPLOAD_STEP).await;
                if fails && step == DEMO_FAILURE_STEP {
                    this.update(cx, |this, cx| {
                        this.finish_upload_in_demo(id, UploadResult::Failed, cx)
                    })
                    .ok();
                    return;
                }
                let percent = (u32::from(step) * 100 / u32::from(DEMO_UPLOAD_STEPS)) as u8;
                this.update(cx, |this, cx| this.set_progress(id, percent, cx))
                    .ok();
            }
            let reference = FileReference {
                attachment_id: format!("demo-attachment-{id}"),
                content_url: format!("https://demo.invalid/files/{}", job.name),
                name: job.name,
            };
            let uploaded = UploadedFile {
                drive_id: "demo-drive".to_owned(),
                item_id: reference.attachment_id.clone(),
                name: reference.name.clone(),
                web_url: reference.content_url.clone(),
                web_dav_url: None,
                etag: String::new(),
                home_drive: false,
            };
            let done = DoneFile {
                reference,
                uploaded: Some(uploaded),
            };
            this.update(cx, |this, cx| {
                this.finish_upload_in_demo(id, UploadResult::Done(done), cx)
            })
            .ok();
        });
        self.uploads.insert(id, UploadHandle::Demo(task));
    }
    pub(super) fn set_progress(&mut self, id: u64, percent: u8, cx: &mut Context<Self>) {
        self.tray_of(id).set_progress(id, percent);
        cx.notify();
    }
    pub(super) fn finish_upload(&mut self, id: u64, result: UploadResult) -> Option<UploadedFile> {
        self.uploads.remove(&id);
        self.tray_of(id).finish_upload(id, result)
    }
    pub(super) fn finish_upload_in_demo(
        &mut self,
        id: u64,
        result: UploadResult,
        cx: &mut Context<Self>,
    ) {
        self.finish_upload(id, result);
        cx.notify();
    }
    pub(super) fn remove_attachment(&mut self, id: u64, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.uploads.remove(&id) {
            handle.cancel();
        }
        if let Some(edit) = &mut self.editing
            && let Some(file) = self.tray.file_id(id)
            && edit.kept.shown_files.contains(&file)
        {
            edit.kept.removed_files.push(file);
        }
        let uploaded = self.tray.remove(id);
        self.keep_failed_edit(cx);
        self.discard_uploaded(uploaded.into_iter().collect(), cx);
        self.schedule_draft_save(cx);
        cx.notify();
    }
    pub(super) fn retry_attachment(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.files_refused(cx) {
            self.remove_attachment(id, window, cx);
            self.tray.set_notice(tr(super::attach_menu::FILES_EXTERNAL));
        } else if let Some(job) = self.tray.retry(id) {
            self.start_upload(job, cx);
        }
        cx.notify();
    }
}

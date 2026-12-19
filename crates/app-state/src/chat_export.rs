//! Saving a whole chat: the full history from the store, the images and the shared files of the
//! chat next to one HTML and one Markdown document. Triggered from the chat menu.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::Utc;
use gpui_kit::Context;
use teams_core::{
    ExportPlan, ExportedMessage, html_document, markdown_document, message_html, message_markdown,
};

use crate::app_state::AppState;
use crate::backend::Engine;
use crate::notice::{NoticeAction, short_error};
use crate::runtime;

const IMAGE_DIR: &str = "images";
const FILE_DIR: &str = "attachments";
/// One paging round per request; a chat cannot have more pages than this.
const MAX_HISTORY_ROUNDS: usize = 500;
/// The store read of a very long chat; generous, a row is small.
const HISTORY_LIMIT: usize = 200_000;

enum ExportEvent {
    Progress(usize, usize),
    Finished(Result<PathBuf, String>),
}

/// The folder the export writes into: `<directory>/<chat title> <date>`, the next free name when
/// that is taken.
fn export_folder(directory: &Path, title: &str) -> PathBuf {
    directory.join(app_base::downloads::free_name(
        directory,
        &chat_export_folder_name(title),
    ))
}

/// The folder name the export proposes, also what the save prompt suggests.
pub fn chat_export_folder_name(title: &str) -> String {
    let stamp = Utc::now().format("%Y-%m-%d");
    app_base::downloads::safe_file_name(&format!("{title} {stamp}"))
}

fn image_extension(content_type: &str, url: &str) -> String {
    let from_type = content_type.split(';').next().unwrap_or_default().trim();
    let extension = match from_type {
        "image/jpeg" => "jpg",
        "image/svg+xml" => "svg",
        other => other.strip_prefix("image/").unwrap_or(""),
    };
    if !extension.is_empty() && extension.len() <= 5 {
        return extension.to_owned();
    }
    let tail = url
        .rsplit(['/', '?'])
        .next()
        .unwrap_or_default()
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        tail.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg"
    ) {
        return tail;
    }
    "png".to_owned()
}

/// Fetches one image into the export and returns its path inside the folder, `Err` when the bytes
/// could not be had; the renderer then keeps the original remote url.
async fn export_image(
    engine: &Engine,
    image: &teams_core::ImageRef,
    folder: &Path,
    file_name: &str,
) -> Result<String, String> {
    let reference = image.full_size().unwrap_or_else(|| image.clone());
    let _ = engine.fetch_image(&reference).await;
    let stored = engine
        .image(reference.key())
        .ok_or_else(|| "the image could not be downloaded".to_owned())?;
    let extension = image_extension(&stored.content_type, reference.key());
    let directory = folder.join(IMAGE_DIR);
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let target = directory.join(format!("{}.{}", file_name, extension));
    std::fs::write(&target, &stored.bytes).map_err(|error| error.to_string())?;
    Ok(format!("{IMAGE_DIR}/{}.{}", file_name, extension))
}

/// Downloads one shared file into the export with the same `.part` safety as chat downloads and
/// returns its path inside the folder.
async fn export_file(
    engine: &Engine,
    url: &str,
    name: &str,
    folder: &Path,
) -> Result<String, String> {
    let directory = folder.join(FILE_DIR);
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let target = directory.join(app_base::downloads::free_name(&directory, name));
    let mut part = app_base::downloads::PartFile::create_at(&target, None)
        .map_err(|error| short_error(&error))?;
    let write = |bytes: &[u8]| part.write(bytes);
    engine
        .download_file(url, write, |_| {})
        .await
        .map_err(|error| short_error(&error))?;
    let path = part.finish().map_err(|error| short_error(&error))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    Ok(format!("{FILE_DIR}/{name}"))
}

impl AppState {
    /// Saves the whole chat into `<directory>/<chat title>`: full history, images and shared
    /// files, as one HTML and one Markdown document. The menu decides the directory: the prompt
    /// target when "ask where to save" is on, the Downloads folder otherwise.
    pub fn start_chat_export(
        &mut self,
        chat_id: &str,
        title: &str,
        directory: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.raise_notice(app_base::ui_locale::tr("chat_export.saving"), None, cx);
        let engine = self.engine.clone();
        let store = self.store.clone();
        let chat_id = chat_id.to_owned();
        let title = title.to_owned();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<ExportEvent>();
        drop(runtime::spawn(async move {
            let outcome = run_export(
                engine.as_deref(),
                &store,
                &chat_id,
                &title,
                &directory,
                &sender,
            )
            .await;
            let _ = sender.send(ExportEvent::Finished(outcome));
        }));
        cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.recv().await {
                let updated = this.update(cx, |state, cx| match event {
                    ExportEvent::Progress(done, total) => state.chat_export_progress(done, total),
                    ExportEvent::Finished(outcome) => state.finish_chat_export(outcome, cx),
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn chat_export_progress(&mut self, done: usize, total: usize) {
        log::info!("chat export: {done} of {total} files saved");
    }

    fn finish_chat_export(&mut self, outcome: Result<PathBuf, String>, cx: &mut Context<Self>) {
        match outcome {
            Ok(folder) => {
                let reveal = folder.clone();
                let action = NoticeAction::new(
                    &app_base::ui_locale::tr("downloads.show_in_folder"),
                    move |_, _| {
                        app_base::downloads::reveal_in_file_manager(&reveal);
                    },
                );
                self.raise_notice(
                    app_base::ui_locale::tr_with(
                        "chat_export.saved",
                        &[("path", &folder.display().to_string())],
                    ),
                    Some(action),
                    cx,
                );
            }
            Err(reason) => {
                self.raise_notice(
                    app_base::ui_locale::tr_with("chat_export.failed", &[("reason", &reason)]),
                    None,
                    cx,
                );
            }
        }
    }
}

/// Walks the history, downloads the media and writes the documents. Runs off the UI thread.
async fn run_export(
    engine: Option<&Engine>,
    store: &store::Store,
    chat_id: &str,
    title: &str,
    directory: &Path,
    events: &tokio::sync::mpsc::UnboundedSender<ExportEvent>,
) -> Result<PathBuf, String> {
    if let Some(engine) = engine {
        for _ in 0..MAX_HISTORY_ROUNDS {
            let state = store
                .sync_state(chat_id)
                .map_err(|error| short_error(&error))?;
            if state.is_some_and(|state| !state.has_more) {
                break;
            }
            engine
                .load_older(chat_id)
                .await
                .map_err(|error| short_error(&error))?;
        }
    }
    let records = store
        .messages(chat_id, None, HISTORY_LIMIT)
        .map_err(|error| short_error(&error))?;
    if records.is_empty() {
        return Err("the chat has no messages to save".to_owned());
    }
    let folder = export_folder(directory, title);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let plan = ExportPlan::collect(&records);
    let total = plan.images.len() + plan.files.len();
    let mut done = 0;

    let mut image_paths: HashMap<String, String> = HashMap::new();
    let mut file_paths: HashMap<String, String> = HashMap::new();
    if let Some(engine) = engine {
        for (number, image) in plan.images.iter().enumerate() {
            let file_name = format!("image-{:03}", number + 1);
            match export_image(engine, image, &folder, &file_name).await {
                Ok(path) => {
                    image_paths.insert(image.key().to_owned(), path);
                }
                Err(error) => log::warn!("export image skipped: {error}"),
            }
            done += 1;
            let _ = events.send(ExportEvent::Progress(done, total));
        }
        for file in &plan.files {
            match export_file(engine, &file.url, &file.name, &folder).await {
                Ok(path) => {
                    file_paths.insert(file.url.clone(), path.clone());
                    if let Some(id) = &file.id {
                        file_paths.insert(id.clone(), path);
                    }
                }
                Err(error) => log::warn!("export file skipped: {error}"),
            }
            done += 1;
            let _ = events.send(ExportEvent::Progress(done, total));
        }
    }

    let unknown_author = app_base::ui_locale::tr("state.message.unknown_author");
    let video_label = app_base::ui_locale::tr("chat_export.video");
    let removed = app_base::ui_locale::tr("conversation.deleted_tombstone");
    let mut messages: Vec<ExportedMessage> = Vec::with_capacity(records.len());
    for record in &records {
        messages.push(ExportedMessage {
            author: record
                .sender_name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| unknown_author.clone()),
            created_at: record.created_at,
            edited: record.edited_at.is_some(),
            html: message_html(record, &image_paths, &file_paths, &video_label),
            markdown: message_markdown(record, &image_paths, &file_paths),
        });
    }

    let safe_title = app_base::downloads::safe_file_name(title);
    let html_name = app_base::downloads::free_name(&folder, &format!("{safe_title}.html"));
    let markdown_name = app_base::downloads::free_name(&folder, &format!("{safe_title}.md"));
    std::fs::write(
        folder.join(&html_name),
        html_document(title, &messages, &removed),
    )
    .map_err(|error| error.to_string())?;
    std::fs::write(
        folder.join(&markdown_name),
        markdown_document(title, &messages, &removed),
    )
    .map_err(|error| error.to_string())?;
    Ok(folder)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_takes_the_next_free_name_when_one_is_taken() {
        let directory = tempfile::tempdir().unwrap();
        let title = "Team chat";
        let first = export_folder(directory.path(), title);
        std::fs::create_dir_all(&first).unwrap();
        let second = export_folder(directory.path(), title);
        assert_ne!(first, second);
        assert!(first.display().to_string().contains("Team chat"));
    }

    #[test]
    fn the_image_extension_follows_the_content_type_then_the_url() {
        assert_eq!(image_extension("image/png", "https://x/y"), "png");
        assert_eq!(
            image_extension("image/jpeg; charset=x", "https://x/y"),
            "jpg"
        );
        assert_eq!(image_extension("", "https://x/y/photo.GIF"), "gif");
        assert_eq!(image_extension("", "https://x/y/noext"), "png");
        assert_eq!(image_extension("text/plain", "https://x/y/a.png"), "png");
    }
}

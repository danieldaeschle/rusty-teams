use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use chrono::Utc;
use graph::HostedImage;
use store::{ImageFileCache, ImageRecord};

use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::external_image::external_image_url;
use crate::image_size::sniff;
use crate::remote::Remote;
use crate::stored::ImageRef;
use url::Url;

pub const IMAGE_CACHE_MAX_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredImage {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// An image only the signed-in account can load: the Teams link image proxy or an AMS object.
/// A plain web request gets 401 for these, so they go through [`SyncEngine::fetch_image`] instead.
pub fn is_account_image_url(url: &str) -> bool {
    chatsvc::is_link_image_url(url) || chatsvc::is_ams_image_url(url)
}

impl<R: Remote> SyncEngine<R> {
    /// Keeps downloaded images as files in `directory` (least recently used evicted above `max_total_bytes`) instead of the database.
    /// Engines on one folder, the orgs of one account, share its index: see [`ImageFileCache::shared`].
    pub fn with_image_dir(mut self, directory: &Path, max_total_bytes: u64) -> Result<Self> {
        self.image_files = Some(ImageFileCache::shared(directory, max_total_bytes)?);
        Ok(self)
    }

    /// Whether images are kept as files. Without a folder they live in the database, and a view that draws
    /// images from a file path cannot show a downloaded public picture.
    pub fn has_image_dir(&self) -> bool {
        self.image_files.is_some()
    }

    /// Cached file of the image, `None` when not downloaded yet or no image directory is set.
    pub fn image_path(&self, image: &ImageRef) -> Option<PathBuf> {
        self.image_files.as_ref()?.path(image.key())
    }

    pub fn image(&self, key: &str) -> Option<StoredImage> {
        let (bytes, content_type) = match &self.image_files {
            Some(files) => (std::fs::read(files.path(key)?).ok()?, String::new()),
            None => {
                let record = self.store.image(key).ok().flatten()?;
                (record.bytes, record.content_type)
            }
        };
        let size = sniff(&bytes);
        Some(StoredImage {
            content_type: if content_type.is_empty() {
                size.as_ref()
                    .map_or_else(String::new, |info| info.content_type.to_owned())
            } else {
                content_type
            },
            width: size.as_ref().map(|info| info.width),
            height: size.as_ref().map(|info| info.height),
            bytes,
        })
    }

    /// Downloads once. Returns the local file when an image directory is set; `None` when another fetch of the same image is running.
    /// Emits `ImagesChanged` once stored.
    pub async fn fetch_image(&self, image: &ImageRef) -> Result<Option<PathBuf>> {
        let key = image.key();
        if let Some(path) = self.image_path(image) {
            return Ok(Some(path));
        }
        if self.image_files.is_none() && self.store.has_image(key)? {
            return Ok(None);
        }
        let Some(_claim) = self.claim_image(key) else {
            return Ok(None);
        };
        self.download_image(key).await
    }

    /// A public card picture, downloaded through the Teams image proxy, never directly from its host.
    /// Refused for anything but https and for images only the account can load.
    /// Emits `ImagesChanged` once stored, like [`Self::fetch_image`].
    pub async fn fetch_public_image(&self, image: &ImageRef) -> Result<Option<PathBuf>> {
        let key = image.key();
        let public = Url::parse(key).is_ok_and(|url| url.scheme() == "https");
        if !public || is_account_image_url(key) {
            return Err(Error::Unsupported("public images"));
        }
        if let Some(path) = self.image_path(image) {
            return Ok(Some(path));
        }
        if self.image_files.is_none() && self.store.has_image(key)? {
            return Ok(None);
        }
        let Some(_claim) = self.claim_image(key) else {
            return Ok(None);
        };
        self.download_public_image(key).await
    }

    async fn download_public_image(&self, key: &str) -> Result<Option<PathBuf>> {
        let photo = match self
            .remote
            .hosted_content(&chatsvc::card_image_proxy_url(key))
            .await
        {
            Ok(photo) => photo,
            // The proxy for pasted internet pictures also keeps the host from seeing the reader.
            Err(_) => {
                self.remote
                    .hosted_content(&chatsvc::image_proxy_url(key))
                    .await?
            }
        };
        let path = self.store_image(key, photo.bytes, photo.content_type)?;
        let _ = self.events.send(CoreEvent::ImagesChanged {
            keys: vec![key.to_owned()],
        });
        Ok(path)
    }

    async fn download_image(&self, key: &str) -> Result<Option<PathBuf>> {
        let photo = match external_image_url(key) {
            Some(url) => self.remote.external_image(&url).await?,
            None => self.remote.hosted_content(key).await?,
        };
        let path = self.store_image(key, photo.bytes, photo.content_type)?;
        let _ = self.events.send(CoreEvent::ImagesChanged {
            keys: vec![key.to_owned()],
        });
        Ok(path)
    }

    pub(crate) fn seed_images(&self, images: &[(&str, &HostedImage)]) -> Result<()> {
        let mut seeded = Vec::new();
        for (key, image) in images {
            let cached = match &self.image_files {
                Some(files) => files.path(key).is_some(),
                None => self.store.has_image(key)?,
            };
            if cached {
                continue;
            }
            self.store_image(key, image.bytes.to_vec(), image.content_type.clone())?;
            seeded.push((*key).to_owned());
        }
        if !seeded.is_empty() {
            let _ = self.events.send(CoreEvent::ImagesChanged { keys: seeded });
        }
        Ok(())
    }

    fn store_image(
        &self,
        key: &str,
        bytes: Vec<u8>,
        content_type: String,
    ) -> Result<Option<PathBuf>> {
        match &self.image_files {
            Some(files) => {
                let extension = file_extension(&content_type, &bytes);
                Ok(Some(files.put(key, &bytes, extension)?))
            }
            None => {
                self.store.put_image(
                    &ImageRecord {
                        key: key.to_owned(),
                        bytes,
                        content_type,
                        fetched_at: Utc::now(),
                    },
                    IMAGE_CACHE_MAX_BYTES,
                )?;
                Ok(None)
            }
        }
    }

    /// The bytes of an image pasted with HTML, fetched like Teams web does before it uploads it
    /// to the chat: a Teams image through AMS, a GIF or sticker straight from its host, an image
    /// from another site through the Teams image proxy unless the messaging policy forbids it.
    pub async fn pasted_image(&self, src: &str) -> Result<Vec<u8>> {
        if let Some(bytes) = data_url_image(src) {
            return Ok(bytes);
        }
        if let Some(url) = external_image_url(src) {
            return Ok(self.remote.external_image(&url).await?.bytes);
        }
        let teams = chatsvc::hosted_content_image_url(src);
        if chatsvc::is_ams_object_url(teams.as_deref().unwrap_or(src)) {
            return Ok(self.remote.hosted_content(src).await?.bytes);
        }
        let web = Url::parse(src).is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
        if !web {
            return Err(Error::Unsupported("pasted image source"));
        }
        if !self
            .remote
            .allow_paste_internet_image()
            .await
            .unwrap_or(true)
        {
            return Err(Error::Unsupported("pasting internet images"));
        }
        // An image already behind the Teams image proxy is an internet image too.
        let url = if chatsvc::is_link_image_url(src) {
            src.to_owned()
        } else {
            chatsvc::image_proxy_url(src)
        };
        Ok(self.remote.hosted_content(&url).await?.bytes)
    }

    /// Marks the image as being downloaded until the returned claim is dropped, also when the download
    /// is cancelled halfway, so a later request is not turned away for good. `None` while another runs.
    fn claim_image(&self, key: &str) -> Option<ImageClaim<'_>> {
        let claimed = self
            .images_in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.to_owned());
        claimed.then(|| ImageClaim {
            in_flight: &self.images_in_flight,
            key: key.to_owned(),
        })
    }
}

struct ImageClaim<'a> {
    in_flight: &'a std::sync::Mutex<std::collections::HashSet<String>>,
    key: String,
}

impl Drop for ImageClaim<'_> {
    fn drop(&mut self) {
        self.in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.key);
    }
}

/// The bytes of a base64 `data:image/...` URL.
pub fn data_url_image(src: &str) -> Option<Vec<u8>> {
    let (meta, data) = src.trim_start().split_once(',')?;
    let meta = meta.to_ascii_lowercase();
    let mut params = meta.strip_prefix("data:")?.split(';').map(str::trim);
    if !params.next()?.starts_with("image/") || params.next_back() != Some("base64") {
        return None;
    }
    let data: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD_NO_PAD.decode(data.trim_end_matches('=')).ok()
}

fn file_extension(content_type: &str, bytes: &[u8]) -> &'static str {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let kind = if media_type.is_empty() {
        sniff(bytes).map_or("", |info| info.content_type)
    } else {
        media_type.as_str()
    };
    match kind {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        _ => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::file_extension;

    #[test]
    fn file_extension_strips_parameters_and_ignores_case() {
        assert_eq!(file_extension("video/mp4; codecs=\"avc1\"", &[]), "mp4");
        assert_eq!(file_extension("Video/MP4", &[]), "mp4");
        assert_eq!(file_extension("image/jpeg; charset=binary", &[]), "jpg");
    }
}

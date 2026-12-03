use chrono::{DateTime, Duration, Utc};
use futures_util::stream::{self, StreamExt};
use graph::Photo;
use store::{AvatarRecord, is_bot_id};

use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::remote::Remote;

const AVATAR_MAX_AGE_DAYS: i64 = 7;
const AVATAR_BATCH: usize = 60;
const PHOTO_RENDITION_SINCE: &str = "2026-10-17T17:00:00Z";
const TEAM_AVATAR_PREFIX: &str = "team:";
const CHAT_PICTURE_PREFIX: &str = "chat-picture:";
/// Group pictures come as the uploaded original; they are kept at the size user photos are fetched at.
const CHAT_PICTURE_SIDE: u32 = 240;
/// A picture that could not be fetched is asked for again after this long, not on every sidebar render.
const CHAT_PICTURE_RETRY: Duration = Duration::hours(1);
const CHAT_PICTURES_IN_FLIGHT: usize = 4;
const CHAT_PICTURE_MAX_SIDE: u32 = 4096;
const CHAT_PICTURE_MAX_ALLOC: u64 = 64 * 1024 * 1024;

/// Team pictures share the avatar cache under this key; Teams serves a lettered tile for teams without one.
pub fn team_avatar_key(team_id: &str) -> String {
    format!("{TEAM_AVATAR_PREFIX}{team_id}")
}

/// A group chat's picture shares the avatar cache under this key; a changed picture has a new url, so a new key.
pub fn chat_picture_key(picture_url: &str) -> String {
    format!("{CHAT_PICTURE_PREFIX}{picture_url}")
}

/// The picture as kept: as it came when it fits `CHAT_PICTURE_SIDE`, else scaled down to it as PNG.
/// `None` when it cannot be read within the limits: the chat then shows its members' faces.
fn fitted_picture(bytes: Vec<u8>, content_type: String) -> Option<(Vec<u8>, String)> {
    // Any member can set the picture: bound the decode so a crafted file cannot take the memory.
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(CHAT_PICTURE_MAX_SIDE);
    limits.max_image_height = Some(CHAT_PICTURE_MAX_SIDE);
    limits.max_alloc = Some(CHAT_PICTURE_MAX_ALLOC);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let picture = reader.decode().ok()?;
    if picture.width().max(picture.height()) <= CHAT_PICTURE_SIDE {
        return Some((bytes, content_type));
    }
    let mut png = Vec::new();
    picture
        .thumbnail(CHAT_PICTURE_SIDE, CHAT_PICTURE_SIDE)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some((png, "image/png".to_owned()))
}

fn avatar_cutoff(now: DateTime<Utc>) -> DateTime<Utc> {
    let since = DateTime::parse_from_rfc3339(PHOTO_RENDITION_SINCE)
        .map(|since| since.with_timezone(&Utc))
        .unwrap_or(DateTime::UNIX_EPOCH);
    (now - Duration::days(AVATAR_MAX_AGE_DAYS)).max(since)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Avatar {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

impl<R: Remote> SyncEngine<R> {
    pub fn avatar(&self, user_id: &str) -> Option<Avatar> {
        let record = self.store.avatar(user_id).ok().flatten()?;
        Some(Avatar {
            bytes: record.bytes?,
            content_type: record.content_type,
        })
    }

    pub async fn fetch_avatars(&self, user_ids: &[String]) -> Result<()> {
        let cutoff = avatar_cutoff(Utc::now());
        let mut unique = user_ids.to_vec();
        unique.sort();
        unique.dedup();
        let wanted = self.store.avatar_ids_needing_fetch(&unique, cutoff)?;
        let claimed = self.claim_avatar_ids(wanted);
        let outcome = self.fetch_claimed_avatars(&claimed).await;
        self.release_avatar_ids(&claimed);
        outcome
    }

    async fn fetch_claimed_avatars(&self, claimed: &[String]) -> Result<()> {
        let (bots, people): (Vec<String>, Vec<String>) = claimed
            .iter()
            .cloned()
            .partition(|user_id| is_bot_id(user_id));
        let mut first_error = None;
        let mut fetched_any = false;
        if !bots.is_empty() {
            match self.fetch_bot_icons(&bots).await {
                Ok(changed) => {
                    fetched_any = true;
                    if !changed.is_empty() {
                        let _ = self
                            .events
                            .send(CoreEvent::AvatarsChanged { user_ids: changed });
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        let (pictures, people): (Vec<String>, Vec<String>) = people
            .into_iter()
            .partition(|key| key.starts_with(CHAT_PICTURE_PREFIX));
        let (teams, people): (Vec<String>, Vec<String>) = people
            .into_iter()
            .partition(|key| key.starts_with(TEAM_AVATAR_PREFIX));
        for chunk in teams
            .chunks(AVATAR_BATCH)
            .chain(people.chunks(AVATAR_BATCH))
        {
            let photos = match chunk.first() {
                Some(key) if key.starts_with(TEAM_AVATAR_PREFIX) => {
                    let team_ids: Vec<String> = chunk
                        .iter()
                        .map(|key| key.trim_start_matches(TEAM_AVATAR_PREFIX).to_owned())
                        .collect();
                    self.remote.team_photos(&team_ids).await
                }
                _ => self.remote.user_photos(chunk).await,
            };
            let photos = match photos {
                Ok(photos) => photos,
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            let mut changed = Vec::new();
            for (user_id, photo) in chunk.iter().zip(photos) {
                let (bytes, content_type) = match photo {
                    Ok(Some(photo)) => (Some(photo.bytes), photo.content_type),
                    Ok(None) => (None, String::new()),
                    Err(error) => {
                        first_error.get_or_insert(error);
                        continue;
                    }
                };
                fetched_any = true;
                if bytes.is_some() {
                    changed.push(user_id.clone());
                }
                self.store.upsert_avatar(&AvatarRecord {
                    user_id: user_id.clone(),
                    bytes,
                    content_type,
                    fetched_at: Utc::now(),
                })?;
            }
            if !changed.is_empty() {
                let _ = self
                    .events
                    .send(CoreEvent::AvatarsChanged { user_ids: changed });
            }
        }
        // After the people: a group picture is one download each and should not hold their faces back.
        if !pictures.is_empty() {
            match self.fetch_chat_pictures(&pictures).await {
                Ok(()) => fetched_any = true,
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        match first_error {
            Some(error) if !fetched_any => Err(error),
            Some(error) => {
                self.report(format!("some avatars could not be fetched: {error}"));
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Each picture is one chat service image, a few at a time. A failed one is asked for again after `CHAT_PICTURE_RETRY`.
    async fn fetch_chat_pictures(&self, keys: &[String]) -> Result<()> {
        let outcomes: Vec<(String, Result<Photo>)> = stream::iter(keys.iter().cloned())
            .map(|key| async move {
                let url = key.trim_start_matches(CHAT_PICTURE_PREFIX);
                let photo = if chatsvc::is_ams_object_url(url) {
                    self.remote.hosted_content(url).await
                } else {
                    Err(Error::Unsupported(
                        "a chat picture outside the chat service",
                    ))
                };
                (key, photo)
            })
            .buffer_unordered(CHAT_PICTURES_IN_FLIGHT)
            .collect()
            .await;
        let mut first_error = None;
        let mut changed = Vec::new();
        for (key, photo) in outcomes {
            let record = match photo {
                Ok(photo) => {
                    let (bytes, content_type) =
                        fitted_picture(photo.bytes, photo.content_type).unzip();
                    if bytes.is_some() {
                        changed.push(key.clone());
                    }
                    AvatarRecord {
                        user_id: key,
                        bytes,
                        content_type: content_type.unwrap_or_default(),
                        fetched_at: Utc::now(),
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                    AvatarRecord {
                        user_id: key,
                        bytes: None,
                        content_type: String::new(),
                        fetched_at: Utc::now() - Duration::days(AVATAR_MAX_AGE_DAYS)
                            + CHAT_PICTURE_RETRY,
                    }
                }
            };
            self.store.upsert_avatar(&record)?;
        }
        let fetched_none = changed.is_empty();
        if !fetched_none {
            let _ = self
                .events
                .send(CoreEvent::AvatarsChanged { user_ids: changed });
        }
        match first_error {
            Some(error) if fetched_none => Err(error),
            Some(error) => {
                self.report(format!("some chat pictures could not be fetched: {error}"));
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn claim_avatar_ids(&self, wanted: Vec<String>) -> Vec<String> {
        let mut in_flight = self
            .avatars_in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        wanted
            .into_iter()
            .filter(|user_id| in_flight.insert(user_id.clone()))
            .collect()
    }

    fn release_avatar_ids(&self, claimed: &[String]) {
        let mut in_flight = self
            .avatars_in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for user_id in claimed {
            in_flight.remove(user_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbImage::new(width, height)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn a_large_group_picture_is_kept_at_photo_size() {
        let fit = |bytes: Vec<u8>| fitted_picture(bytes, "image/jpeg".to_owned());
        let (small, content_type) = fit(png(600, 300)).unwrap();
        let decoded = image::load_from_memory(&small).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (240, 120));
        assert_eq!(content_type, "image/png");
        let original = png(200, 200);
        assert_eq!(
            fit(original.clone()),
            Some((original, "image/jpeg".to_owned()))
        );
        assert_eq!(fit(b"not an image".to_vec()), None);
        assert_eq!(fit(png(5000, 10)), None);
    }

    #[test]
    fn photos_fetched_before_the_larger_rendition_count_as_stale() {
        let since = DateTime::parse_from_rfc3339(PHOTO_RENDITION_SINCE)
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(avatar_cutoff(since + Duration::days(1)), since);
        let later = since + Duration::days(30);
        assert_eq!(
            avatar_cutoff(later),
            later - Duration::days(AVATAR_MAX_AGE_DAYS)
        );
    }
}

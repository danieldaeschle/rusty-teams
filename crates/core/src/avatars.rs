use std::collections::HashSet;
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use futures_util::stream::{self, StreamExt};
use graph::Photo;
use store::{AvatarRecord, ChatRecord, is_bot_id};

use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::remote::Remote;

const AVATAR_MAX_AGE: Duration = Duration::hours(24);
const AVATAR_BATCH: usize = 60;
const PHOTO_RENDITION_SINCE: &str = "2026-10-17T17:00:00Z";
const TEAM_AVATAR_PREFIX: &str = "team:";
const CHAT_PICTURE_PREFIX: &str = "chat-picture:";
/// Group pictures come as the uploaded original; they are kept at the size user photos are fetched at.
const CHAT_PICTURE_SIDE: u32 = 240;
/// A picture that could not be fetched is asked for again after this long, not on every sidebar render.
const CHAT_PICTURE_RETRY: Duration = Duration::hours(1);
const CHAT_PICTURES_IN_FLIGHT: usize = 4;
const SET_PICTURE_GRACE: std::time::Duration = std::time::Duration::from_secs(120);
const CHAT_PICTURE_MAX_SIDE: u32 = 4096;
const CHAT_PICTURE_MAX_ALLOC: u64 = 64 * 1024 * 1024;
/// Teams takes PNG and JPEG pictures up to 4 MB for a group chat.
pub const MAX_GROUP_PICTURE_BYTES: usize = 4 * 1024 * 1024;
/// The side of the square picture sent: Teams uploads a scaled-down image, not the original.
/// Sides tried from the largest down, until the encoded picture fits.
/// Teams web puts this behind the transparent parts of a picture that it offers.
pub const GROUP_PICTURE_BACKDROP: u32 = 0xF0_F0_F0;
const GROUP_PICTURE_SIDES: [u32; 4] = [400, 320, 240, 160];
const GROUP_PICTURE_JPEG_QUALITIES: [u8; 4] = [85, 75, 65, 50];
const MAX_GROUP_PICTURE_JPEG_BYTES: usize = 16 * 1024;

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

/// A picture chosen for a group chat, as uploaded: a square JPEG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupPicture {
    pub jpeg: Vec<u8>,
}

/// Bounded decode of the chosen file, centre-cropped to a square and scaled down until AMS takes it.
pub fn prepare_group_picture(bytes: &[u8]) -> Result<GroupPicture> {
    square_picture(bytes, 0xFF_FF_FF)
}

/// `prepare_group_picture` for one of the pictures that Teams offers.
pub fn prepare_preset_picture(bytes: &[u8]) -> Result<GroupPicture> {
    square_picture(bytes, GROUP_PICTURE_BACKDROP)
}

fn square_picture(bytes: &[u8], backdrop: u32) -> Result<GroupPicture> {
    if bytes.len() > MAX_GROUP_PICTURE_BYTES {
        return Err(Error::ChatPicture("the picture is larger than 4 MB"));
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(CHAT_PICTURE_MAX_SIDE);
    limits.max_image_height = Some(CHAT_PICTURE_MAX_SIDE);
    limits.max_alloc = Some(CHAT_PICTURE_MAX_ALLOC);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| Error::ChatPicture("not a PNG or JPEG picture"))?;
    if !matches!(
        reader.format(),
        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
    ) {
        return Err(Error::ChatPicture("not a PNG or JPEG picture"));
    }
    reader.limits(limits);
    let picture = reader
        .decode()
        .map_err(|_| Error::ChatPicture("the picture cannot be read"))?;
    let side = picture.width().min(picture.height());
    let square = picture.crop_imm(
        (picture.width() - side) / 2,
        (picture.height() - side) / 2,
        side,
        side,
    );
    // The full crop is scaled once; the smaller tries start from that, not from the original.
    let largest = square.resize_exact(
        GROUP_PICTURE_SIDES[0],
        GROUP_PICTURE_SIDES[0],
        image::imageops::FilterType::Lanczos3,
    );
    let scaled = |target: u32| {
        if target == GROUP_PICTURE_SIDES[0] {
            largest.to_rgba8()
        } else {
            largest
                .resize_exact(target, target, image::imageops::FilterType::Triangle)
                .to_rgba8()
        }
    };
    // Teams' own group pictures are 5-18 KB; the upload is made smaller until it is as small.
    let jpeg = GROUP_PICTURE_SIDES
        .iter()
        .find_map(|target| {
            let resized = scaled(*target);
            GROUP_PICTURE_JPEG_QUALITIES.iter().find_map(|quality| {
                let encoded = encode_jpeg(&resized, backdrop, *quality)?;
                (encoded.len() <= MAX_GROUP_PICTURE_JPEG_BYTES).then_some(encoded)
            })
        })
        .ok_or(Error::ChatPicture(
            "the picture cannot be made small enough",
        ))?;
    Ok(GroupPicture { jpeg })
}

/// JPEG has no alpha: transparent parts show the backdrop.
fn encode_jpeg(square: &image::RgbaImage, backdrop: u32, quality: u8) -> Option<Vec<u8>> {
    let [_, behind @ ..] = backdrop.to_be_bytes();
    let opaque = image::RgbImage::from_fn(square.width(), square.height(), |x, y| {
        let [red, green, blue, alpha] = square.get_pixel(x, y).0;
        let alpha = u16::from(alpha);
        let front = [red, green, blue];
        image::Rgb(std::array::from_fn(|at| {
            let mixed = u16::from(front[at]) * alpha + u16::from(behind[at]) * (255 - alpha);
            (mixed / 255) as u8
        }))
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
        .encode_image(&opaque)
        .ok()?;
    Some(jpeg)
}

pub fn avatar_cutoff(now: DateTime<Utc>) -> DateTime<Utc> {
    let since = DateTime::parse_from_rfc3339(PHOTO_RENDITION_SINCE)
        .map(|since| since.with_timezone(&Utc))
        .unwrap_or(DateTime::UNIX_EPOCH);
    (now - AVATAR_MAX_AGE).max(since)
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
        let claim = self.claim_avatar_ids(wanted);
        self.fetch_claimed_avatars(&claim.ids).await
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
                let previous = self.store.avatar(user_id)?;
                if previous.as_ref().and_then(|record| record.bytes.as_deref()) != bytes.as_deref()
                {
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
        let mut fetched_any = false;
        let mut changed = Vec::new();
        for (key, photo) in outcomes {
            let previous = self.store.avatar(&key)?;
            let record = match photo {
                Ok(photo) => {
                    fetched_any = true;
                    let (bytes, content_type) =
                        fitted_picture(photo.bytes, photo.content_type).unzip();
                    if previous.as_ref().and_then(|record| record.bytes.as_deref())
                        != bytes.as_deref()
                    {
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
                    let (bytes, content_type) = match previous {
                        Some(previous) if previous.bytes.is_some() => {
                            (previous.bytes, previous.content_type)
                        }
                        _ => (None, String::new()),
                    };
                    AvatarRecord {
                        user_id: key,
                        bytes,
                        content_type,
                        fetched_at: Utc::now() - AVATAR_MAX_AGE + CHAT_PICTURE_RETRY,
                    }
                }
            };
            self.store.upsert_avatar(&record)?;
        }
        if !changed.is_empty() {
            let _ = self
                .events
                .send(CoreEvent::AvatarsChanged { user_ids: changed });
        }
        match first_error {
            Some(error) if !fetched_any => Err(error),
            Some(error) => {
                self.report(format!("some chat pictures could not be fetched: {error}"));
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// A listing within `SET_PICTURE_GRACE` of a picture this app set may predate it: the set one stays.
    pub(crate) fn keep_set_pictures(&self, records: &mut [ChatRecord]) {
        let Ok(mut set) = self.set_pictures.lock() else {
            return;
        };
        set.retain(|_, (_, at)| at.elapsed() < SET_PICTURE_GRACE);
        for record in records.iter_mut() {
            if let Some((url, _)) = set.get(&record.id)
                && record.picture_known
            {
                // An empty url is a removal this app just made.
                record.picture_url = (!url.is_empty()).then(|| url.clone());
            }
        }
    }

    /// Keeps a picture this app just set, so the chat or team shows it without fetching it back.
    pub(crate) fn cache_picture(&self, key: String, jpeg: Vec<u8>) -> Result<()> {
        let Some((bytes, content_type)) = fitted_picture(jpeg, "image/jpeg".to_owned()) else {
            return Ok(());
        };
        self.store.upsert_avatar(&AvatarRecord {
            user_id: key.clone(),
            bytes: Some(bytes),
            content_type,
            fetched_at: Utc::now(),
        })?;
        let _ = self.events.send(CoreEvent::AvatarsChanged {
            user_ids: vec![key],
        });
        Ok(())
    }

    fn claim_avatar_ids(&self, wanted: Vec<String>) -> AvatarClaim<'_> {
        let mut in_flight = self
            .avatars_in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ids = wanted
            .into_iter()
            .filter(|user_id| in_flight.insert(user_id.clone()))
            .collect();
        AvatarClaim {
            in_flight: &self.avatars_in_flight,
            ids,
        }
    }
}

struct AvatarClaim<'a> {
    in_flight: &'a Mutex<HashSet<String>>,
    ids: Vec<String>,
}

impl Drop for AvatarClaim<'_> {
    fn drop(&mut self) {
        if self.ids.is_empty() {
            return;
        }
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for user_id in &self.ids {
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
    fn a_chosen_group_picture_is_cropped_to_a_square_and_scaled_down() {
        let picture = prepare_group_picture(&png(1200, 600)).unwrap();
        let jpeg = image::load_from_memory(&picture.jpeg).unwrap();
        assert_eq!(
            image::guess_format(&picture.jpeg).unwrap(),
            image::ImageFormat::Jpeg
        );
        assert_eq!((jpeg.width(), jpeg.height()), (400, 400));
        let small = prepare_group_picture(&png(50, 80)).unwrap();
        assert_eq!(image::load_from_memory(&small.jpeg).unwrap().width(), 400);
    }

    #[test]
    fn a_transparent_picture_gets_the_backdrop_of_teams() {
        let mut clear = Vec::new();
        image::RgbaImage::new(120, 120)
            .write_to(
                &mut std::io::Cursor::new(&mut clear),
                image::ImageFormat::Png,
            )
            .unwrap();
        let corner = |picture: Result<GroupPicture>| {
            let jpeg = image::load_from_memory(&picture.unwrap().jpeg).unwrap();
            jpeg.to_rgb8().get_pixel(0, 0).0
        };
        assert_eq!(corner(prepare_group_picture(&clear)), [255; 3]);
        assert_eq!(corner(prepare_preset_picture(&clear)), [0xF0; 3]);
    }

    #[test]
    fn a_detailed_group_picture_is_made_small_enough_for_ams() {
        let mut seed = 7u32;
        let noise = image::RgbImage::from_fn(1200, 900, |_, _| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let [a, b, c, _] = seed.to_le_bytes();
            image::Rgb([a, b, c])
        });
        let mut bytes = Vec::new();
        noise
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let picture = prepare_group_picture(&bytes).unwrap();
        assert!(picture.jpeg.len() <= MAX_GROUP_PICTURE_JPEG_BYTES);
    }

    #[test]
    fn a_group_picture_outside_the_limits_is_refused() {
        assert!(prepare_group_picture(b"not an image").is_err());
        assert!(prepare_group_picture(&png(5000, 10)).is_err());
        let mut gif = Vec::new();
        image::RgbImage::new(4, 4)
            .write_to(&mut std::io::Cursor::new(&mut gif), image::ImageFormat::Gif)
            .unwrap();
        assert!(prepare_group_picture(&gif).is_err());
        let mut large = png(10, 10);
        large.resize(MAX_GROUP_PICTURE_BYTES + 1, 0);
        assert!(matches!(
            prepare_group_picture(&large),
            Err(Error::ChatPicture(_))
        ));
    }

    #[test]
    fn photos_fetched_before_the_larger_rendition_count_as_stale() {
        let since = DateTime::parse_from_rfc3339(PHOTO_RENDITION_SINCE)
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(avatar_cutoff(since + Duration::days(1)), since);
        let later = since + Duration::days(30);
        assert_eq!(avatar_cutoff(later), later - AVATAR_MAX_AGE);
    }
}

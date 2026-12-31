//! Video clips recorded in the app: uploaded first, then part of the text like a picture.

use std::sync::Arc;

use chatsvc::ams::ClipUpload;
use graph::HostedImage;

use crate::ams_video::video_thumbnail_url;
use crate::engine::{Conversation, SyncEngine};
use crate::error::{Error, Result};
use crate::markdown::escape_html;
use crate::remote::Remote;

const CLIP_ITEMTYPE: &str = "http://schema.skype.com/AMSVideo";
/// What Teams writes for apps that cannot show a clip.
const FALLBACK: &str = "Video-Clip";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedClip {
    /// The chat the clip is for: a new 1:1 chat got its real id with the upload.
    pub conversation_id: String,
    pub url: String,
    pub thumbnail_url: String,
}

/// The element of a clip in the text of a message.
pub fn clip_html(url: &str, seconds: u32, (width, height): (u32, u32)) -> String {
    format!(
        r#"<video src="{}" itemscope="" itemtype="{CLIP_ITEMTYPE}" data-duration="{}" width="{width}" height="{height}">{FALLBACK}</video>"#,
        escape_html(url),
        iso_duration(seconds.max(1)),
    )
}

fn iso_duration(seconds: u32) -> String {
    let part = |value: u32, unit: char| match value {
        0 => String::new(),
        value => format!("{value}{unit}"),
    };
    format!("PT{}{}", part(seconds / 60, 'M'), part(seconds % 60, 'S'))
}

impl<R: Remote> SyncEngine<R> {
    /// Chats only. The clip is readable by the members of the chat, so a 1:1 chat that does not
    /// exist yet is made first. The files stay in the cache, so the clip plays at once.
    pub async fn upload_clip(
        &self,
        conversation_id: &str,
        clip: &ClipUpload,
    ) -> Result<UploadedClip> {
        if !matches!(self.resolve(conversation_id).await?, Conversation::Chat) {
            return Err(Error::Unsupported("a video clip in a channel"));
        }
        let mut conversation_id = conversation_id.to_owned();
        if self.unconfirmed_chat(&conversation_id)?
            && let Some(chat) = self.ensure_one_on_one_for_send(&conversation_id).await?
        {
            conversation_id = chat.conversation_id;
        }
        let uploaded = self.remote.upload_ams_clip(&conversation_id, clip).await?;
        let thumbnail_url = video_thumbnail_url(&uploaded.url)
            .ok_or(Error::Unsupported("a clip outside the media store"))?;
        let file = |content_type: &str, bytes: &[u8]| HostedImage {
            content_type: content_type.to_owned(),
            bytes: Arc::new(bytes.to_vec()),
        };
        // Only a cache: without it both are loaded like anybody's clip.
        let _ = self.seed_images(&[
            (&uploaded.url, &file("video/mp4", &clip.video)),
            (&thumbnail_url, &file("image/jpeg", &clip.thumbnail)),
        ]);
        Ok(UploadedClip {
            conversation_id,
            url: uploaded.url,
            thumbnail_url,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIP: &str = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-a/views/video";

    #[test]
    fn a_clip_is_written_as_teams_does() {
        assert_eq!(
            clip_html(CLIP, 72, (1280, 720)),
            format!(
                r#"<video src="{CLIP}" itemscope="" itemtype="http://schema.skype.com/AMSVideo" data-duration="PT1M12S" width="1280" height="720">Video-Clip</video>"#
            )
        );
        assert_eq!(iso_duration(60), "PT1M");
        assert_eq!(iso_duration(9), "PT9S");
    }
}

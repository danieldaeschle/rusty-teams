use session::{GRAPH, Request, Scope};

use crate::client::{Graph, ensure_graph_url};
use crate::error::{Error, Result};
use crate::models::Photo;
use crate::people::decode_binary;

const CHANNEL_PATH: &str = "/v1.0/teams/";
const SHARES_PATH: &str = "/v1.0/shares/";
const HOSTED_CONTENTS: &str = "/hostedContents/";
const THUMBNAIL: &str = "driveItem/thumbnails/0/large/content";
const SHARES_SCOPE: &str = "Files.ReadWrite.All";
const EXTERNAL_IMAGE_SCOPE: &str = "User.ReadBasic.All";

impl Graph {
    /// Binary GET of a Graph hosted content URL (`.../hostedContents/{id}/$value`).
    pub async fn download_hosted_content(&self, url: &str) -> Result<Photo> {
        ensure_graph_url(url)?;
        let scope = hosted_content_scope(url).ok_or(Error::ForeignNextLink)?;
        let request = Request::binary_get(url);
        let answer = self
            .media_session()
            .batch(std::slice::from_ref(&request), &scope)
            .await?
            .remove(0);
        decode_binary(url, answer)
    }

    /// Anonymous binary GET of a public image URL (GIF or sticker CDN), run inside the page.
    pub async fn download_external_image(&self, url: &str) -> Result<Photo> {
        let request = Request::anonymous_binary_get(url, Vec::new());
        let answer = self
            .media_session()
            .send(request, &Scope::graph(EXTERNAL_IMAGE_SCOPE))
            .await?;
        decode_binary(url, answer)
    }
}

pub fn hosted_content_scope(url: &str) -> Option<Scope> {
    let path = url.strip_prefix(GRAPH)?;
    if path.contains(['?', '#', '\\'])
        || path.split('/').any(|segment| {
            matches!(
                segment.replace("%2e", ".").replace("%2E", ".").as_str(),
                "." | ".."
            )
        })
    {
        return None;
    }
    if path.starts_with(CHANNEL_PATH) && path.contains(HOSTED_CONTENTS) && path.ends_with("/$value")
    {
        Some(Scope::graph("ChannelMessage.Read.All"))
    } else if path
        .strip_prefix(SHARES_PATH)
        .and_then(|share| share.split_once('/'))
        .is_some_and(|(_, item)| item == THUMBNAIL)
    {
        Some(Scope::graph(SHARES_SCOPE))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_follows_the_conversation_kind() {
        let chat =
            "https://graph.microsoft.com/v1.0/chats/19%3Aa/messages/1/hostedContents/2/$value";
        let channel = "https://graph.microsoft.com/v1.0/teams/t/channels/c/messages/1/hostedContents/2/$value";
        assert!(hosted_content_scope(chat).is_none());
        assert_eq!(
            hosted_content_scope(channel).unwrap().name,
            "ChannelMessage.Read.All"
        );
        let thumbnail =
            "https://graph.microsoft.com/v1.0/shares/u!aHR0cA/driveItem/thumbnails/0/large/content";
        assert_eq!(
            hosted_content_scope(thumbnail).unwrap().name,
            "Files.ReadWrite.All"
        );
        for other in [
            "me",
            "teams/t/channels",
            "teams/t/channels/c/messages/1/hostedContents/2/$value?x=1",
            "teams/t/../../me/hostedContents/2/$value",
            "teams/t/%2e%2E/hostedContents/2/$value",
            "shares/u!aHR0cA/driveItem",
            "shares/u!aHR0cA/driveItem/content",
        ] {
            let url = format!("https://graph.microsoft.com/v1.0/{other}");
            assert!(hosted_content_scope(&url).is_none(), "{other}");
        }
    }
}

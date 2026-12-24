use serde::Deserialize;
use session::Request;

use super::{CsaTransport, Pins};
use crate::messages::{encode, ensure_success};
use crate::{Error, Result};

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TagCard {
    pub tag_id: String,
    pub tag_name: String,
    pub member_count: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    tag_cards: Vec<TagCard>,
    continuation_token: Option<String>,
}

impl<T: CsaTransport> Pins<T> {
    /// Teams addresses tag cards by the team's thread, not the Graph group id.
    pub async fn tag_cards(&self, team_thread: &str) -> Result<Vec<TagCard>> {
        let url = format!(
            "{}/teams/{}/tagCards?tagType=team",
            self.api_url,
            encode(team_thread)
        );
        let mut cards = Vec::new();
        let mut continuation = None;
        for _ in 0..20 {
            let mut request = Request::get(url.clone());
            if let Some(token) = continuation {
                request.headers.push(("x-ms-continuation".into(), token));
            }
            let answer = self.transport.send(request).await?;
            ensure_success(&answer)?;
            let page: Page = serde_json::from_value(answer.body)
                .map_err(|_| Error::UnexpectedAnswer("invalid team tag cards".into()))?;
            cards.extend(page.tag_cards.into_iter().filter(|tag| {
                !tag.tag_id.is_empty()
                    && !tag.tag_name.trim().is_empty()
                    && tag.member_count != Some(0)
            }));
            continuation = page.continuation_token.filter(|value| !value.is_empty());
            if continuation.is_none() {
                return Ok(cards);
            }
        }
        Err(Error::UnexpectedAnswer("too many team tag pages".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use session::ApiResponse;
    use std::cell::Cell;

    struct Pages(Cell<usize>);

    impl CsaTransport for Pages {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            assert_eq!(
                request.url,
                "https://teams.cloud.microsoft/api/csa/emea/api/v1/teams/19%3Ateam%40thread.tacv2/tagCards?tagType=team"
            );
            let body = if self.0.replace(1) == 0 {
                assert!(request.headers.is_empty());
                json!({"tagCards":[{"tagId":"unused","tagName":"Empty","memberCount":0}], "continuationToken":"next"})
            } else {
                assert_eq!(
                    request.headers,
                    vec![("x-ms-continuation".into(), "next".into())]
                );
                json!({"tagCards":[{"tagId":"short","tagName":"Design","memberCount":3}], "continuationToken":""})
            };
            Ok(ApiResponse {
                status: 200,
                body,
                retry_after: None,
            })
        }
    }

    #[tokio::test]
    async fn reads_team_tag_cards_across_pages_and_skips_empty_groups() {
        let client = Pins::with_transport(Pages(Cell::new(0)), "emea");
        let tags = client.tag_cards("19:team@thread.tacv2").await.unwrap();
        assert_eq!(
            tags,
            [TagCard {
                tag_id: "short".into(),
                tag_name: "Design".into(),
                member_count: Some(3)
            }]
        );
    }
}

//! Every app that the organization allows, for the side panel of a meeting.

use serde_json::Value;
use session::Request;

use super::meeting::stands_in_panel;
use super::tab_apps::{TabApp, tab_app};
use super::{CardActions, CardTransport};
use crate::error::{Error, Result};

const CONTINUATION_HEADER: &str = "x-ms-continuation";
const MAX_PAGES: usize = 50;

/// The apps of one page that an added tab brings into the side panel, and where the next page is.
pub fn parse_catalog_page(body: &Value) -> Result<(Vec<TabApp>, Option<String>)> {
    let definitions = body["value"]["appDefinitions"]
        .as_array()
        .ok_or_else(|| Error::UnexpectedAnswer("no app definitions".into()))?;
    let apps = (definitions.iter())
        .filter(|definition| stands_in_panel(definition))
        .filter_map(|definition| tab_app(definition, Some(definition.clone())))
        .collect();
    let next = body["value"]["continuationToken"].as_str();
    Ok((
        apps,
        next.filter(|next| !next.is_empty()).map(str::to_owned),
    ))
}

impl<T: CardTransport> CardActions<T> {
    /// "Optimized for meetings" in Teams, by name.
    pub async fn meeting_catalog(&self) -> Result<Vec<TabApp>> {
        let mut found: Vec<TabApp> = Vec::new();
        let mut next: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = Request::get(format!("{}/users/apps/definitionsv2", self.mt_base));
            if let Some(next) = &next {
                request.headers = vec![(CONTINUATION_HEADER.to_owned(), next.clone())];
            }
            let body = self.read_apps(request, "definitionsv2").await?;
            let (apps, following) = parse_catalog_page(&body)?;
            found.extend(apps);
            if following.is_none() || following == next {
                break;
            }
            next = following;
        }
        found.sort_by_cached_key(|found| found.app.name.to_lowercase());
        found.dedup_by(|a, b| a.app.app_id.eq_ignore_ascii_case(&b.app.app_id));
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use session::{ApiResponse, Request, Scope};
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use crate::cards::{CardActions, CardTransport};
    use crate::error::Result;

    struct Pages {
        answers: Mutex<VecDeque<Value>>,
        requests: Mutex<Vec<Request>>,
    }

    impl CardTransport for Pages {
        async fn send(&self, request: Request, _scope: Scope) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request);
            let body = self.answers.lock().unwrap().pop_front().unwrap();
            Ok(ApiResponse {
                status: 200,
                body,
                retry_after: None,
            })
        }
    }

    fn page(names: &[(&str, &str)], next: &str) -> Value {
        let app = |(name, place): &(&str, &str)| {
            json!({"id": name, "name": name, "galleryTabs": [{
                "scopes": ["GroupChat"], "context": [place],
                "configurationUrl": "https://app.example/setup",
            }]})
        };
        let apps: Vec<Value> = names.iter().map(app).collect();
        json!({"value": {"appDefinitions": apps, "continuationToken": next}})
    }

    #[tokio::test]
    async fn the_apps_for_meetings_come_from_every_page() {
        let first = [("Whiteboard", "MeetingSidePanel"), ("Wiki", "ChannelTab")];
        let pages = [
            page(&first, "more"),
            page(&[("Agenda", "meetingSidePanel")], ""),
        ];
        let pages = Pages {
            answers: Mutex::new(pages.into()),
            requests: Mutex::default(),
        };
        let cards = CardActions::with_transport(pages, "emea", "emea");
        let found = cards.meeting_catalog().await.unwrap();
        let names: Vec<&str> = found.iter().map(|found| found.app.name.as_str()).collect();
        assert_eq!(names, ["Agenda", "Whiteboard"]);
        assert!(found.iter().all(|found| found.to_add.is_some()));
        let requests = cards.transport.requests.lock().unwrap();
        assert!(requests[0].headers.is_empty());
        let next = ("x-ms-continuation".to_owned(), "more".to_owned());
        assert_eq!(requests[1].headers, [next]);
    }
}

use std::collections::HashMap;

use percent_encoding::percent_decode_str;
use serde_json::Value;
use session::{Request, Scope, Session};

use crate::error::{Error, Result};
use crate::messages::{MessageTransport, SessionMessageTransport, encode, ensure_success};
use crate::pins::{CSA_RESOURCE, CSA_SCOPE, CsaTransport, DEFAULT_REGION, SessionTransport};

const VIEW: &str = "view=msnp24Equivalent";

/// One page of the conversation list as the chat service sends it; `next_url` lists older conversations.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationPage {
    pub conversations: Vec<Value>,
    pub next_url: Option<String>,
}

const FIND_PAGE_SIZE: usize = 100;
const FIND_PAGES: usize = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct MessagePage {
    /// Newest change first, one entry per message id (its newest version).
    pub messages: Vec<Value>,
    /// The service's `backwardLink` to the next older page, moved onto this listing's chat service
    /// URL; `None` at the start of the history, on a link back to this page, or when the link
    /// is not one this listing follows (see `older_unfollowed`).
    pub older_link: Option<String>,
    /// The service named an older page, but through a link this listing does not follow: the
    /// history goes on, it just cannot be read from here. Not the end of the history.
    pub older_unfollowed: bool,
    /// The oldest change in the page (`version`, else arrival). The list is ordered by last change,
    /// so every message that arrived at or after this is in this page or a newer one.
    pub covered_from_ms: Option<i64>,
}

/// One chat with its members and meeting details, from the chat service aggregator.
pub async fn aggregator_chat(session: &Session, chat_id: &str) -> Result<Value> {
    let url = format!(
        "https://teams.cloud.microsoft/api/csa/{DEFAULT_REGION}/api/v1/teams/users/me/chats/{}",
        encode(chat_id)
    );
    let transport = SessionTransport::with_scope(session, Scope::new(CSA_RESOURCE, CSA_SCOPE));
    let answer = transport.send(Request::get(url)).await?;
    ensure_success(&answer)?;
    Ok(answer.body)
}

/// Raw reads of chats, threads and messages for the native chat path.
pub struct ChatListing<T: MessageTransport = SessionMessageTransport> {
    transport: T,
    region: String,
}

impl ChatListing<SessionMessageTransport> {
    pub fn new(session: &Session) -> Self {
        ChatListing::with_transport(SessionMessageTransport::new(session), DEFAULT_REGION)
    }
}

impl<T: MessageTransport> ChatListing<T> {
    pub fn with_transport(transport: T, region: &str) -> Self {
        ChatListing {
            transport,
            region: region.to_owned(),
        }
    }

    fn conversations_url(&self) -> String {
        format!(
            "https://teams.cloud.microsoft/api/chatsvc/{}/v1/users/ME/conversations",
            self.region
        )
    }

    pub fn first_page_url(&self, page_size: usize) -> String {
        format!("{}?{VIEW}&pageSize={page_size}", self.conversations_url())
    }

    pub async fn page(&self, url: &str) -> Result<ConversationPage> {
        let body = self.get(url).await?;
        let conversations = body
            .get("conversations")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| Error::UnexpectedAnswer("no conversations list".into()))?;
        let next_url = body
            .pointer("/_metadata/backwardLink")
            .and_then(Value::as_str)
            .filter(|link| !link.is_empty() && *link != url && !conversations.is_empty())
            .map(str::to_owned);
        Ok(ConversationPage {
            conversations,
            next_url,
        })
    }

    pub async fn conversation(&self, conversation_id: &str) -> Result<Value> {
        let url = crate::conversations::thread_url(&self.region, conversation_id);
        self.get(&url).await
    }

    /// The thread with its members; members carry ids and roles but no names.
    pub async fn thread(&self, thread_id: &str) -> Result<Value> {
        let url = format!(
            "https://teams.cloud.microsoft/api/chatsvc/{}/v1/threads/{}?{VIEW}",
            self.region,
            encode(thread_id)
        );
        self.get(&url).await
    }

    /// A channel's thread summary may only contain the current user. Teams reads
    /// the complete roster from the paged members collection instead.
    pub async fn channel_members(&self, channel_id: &str) -> Result<Vec<Value>> {
        let base = format!(
            "https://teams.cloud.microsoft/api/chatsvc/{}/v1/threads/{}/members",
            self.region,
            encode(channel_id)
        );
        let mut url = format!("{base}?{VIEW}&selectMemberRoles=User%7CAdmin%7CGuest&pageSize=100");
        let mut members = Vec::new();
        let mut visited = std::collections::HashSet::new();
        while visited.insert(url.clone()) {
            let mut page = self.get(&url).await?;
            let rows = page["members"]
                .as_array_mut()
                .ok_or_else(|| Error::UnexpectedAnswer("missing channel members".into()))?;
            members.append(rows);
            let Some(link) = page["nextLink"].as_str().filter(|s| !s.is_empty()) else {
                return Ok(members);
            };
            let query = page_query(PageTarget::Members(channel_id), link)
                .ok()
                .flatten()
                .filter(|q| !q.is_empty())
                .ok_or_else(|| Error::UnexpectedAnswer("invalid channel roster link".into()))?;
            url = format!("{base}?{query}");
        }
        Err(Error::UnexpectedAnswer(
            "repeated channel roster link".into(),
        ))
    }

    pub async fn channel_moderator_ids(
        &self,
        channel_id: &str,
    ) -> Result<std::collections::HashSet<String>> {
        let rows = self.channel_members(channel_id).await?;
        Ok(parse_channel_moderator_ids(&rows))
    }

    /// The newest page of the plain message list, as the Teams web client reads a chat's history.
    pub async fn messages(&self, conversation_id: &str, page_size: usize) -> Result<MessagePage> {
        let url = format!(
            "{}/{}/messages?{VIEW}&pageSize={page_size}&startTime=1",
            self.conversations_url(),
            encode(conversation_id)
        );
        self.message_page(conversation_id, &url).await
    }

    /// The id of the message posted with `client_message_id`, looked for in the newest pages.
    pub async fn find_posted(
        &self,
        conversation_id: &str,
        client_message_id: &str,
    ) -> Result<Option<String>> {
        let mut page = self.messages(conversation_id, FIND_PAGE_SIZE).await?;
        for _ in 0..FIND_PAGES {
            let found = page.messages.iter().find(|message| {
                crate::id_text(&message["clientmessageid"]).as_deref() == Some(client_message_id)
            });
            if let Some(message) = found {
                return Ok(crate::id_text(&message["id"]));
            }
            let Some(link) = page.older_link else {
                break;
            };
            page = self.messages_at(conversation_id, &link).await?;
        }
        Ok(None)
    }

    /// The older page behind `link`, a [`MessagePage::older_link`] of the same conversation.
    /// A link this listing no longer follows, or a page without a message list, is
    /// [`Error::StaleLink`]: asking again cannot help.
    pub async fn messages_at(&self, conversation_id: &str, link: &str) -> Result<MessagePage> {
        let url = self
            .older_page_url(conversation_id, link)
            .ok_or_else(|| Error::StaleLink("not a link of this conversation".into()))?;
        self.message_page(conversation_id, &url)
            .await
            .map_err(|error| match error {
                Error::UnexpectedAnswer(answer) => Error::StaleLink(answer),
                other => other,
            })
    }

    async fn message_page(&self, conversation_id: &str, url: &str) -> Result<MessagePage> {
        let body = self.get(url).await?;
        let listed = body
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| Error::UnexpectedAnswer("no messages list".into()))?;
        // An empty page with a link is not the end: the service can page through a stretch that
        // holds nothing for us (the engine bounds such runs).
        let backward = body
            .pointer("/_metadata/backwardLink")
            .and_then(Value::as_str)
            .filter(|link| !link.is_empty());
        let (older_link, older_unfollowed) = match backward {
            None => (None, false),
            Some(link) => match self.older_page_url(conversation_id, link) {
                Some(older) => (Some(older).filter(|older| older != url), false),
                None => (None, true),
            },
        };
        let messages = newest_versions(listed);
        let covered_from_ms = messages.iter().filter_map(change_ms).min();
        Ok(MessagePage {
            messages,
            older_link,
            older_unfollowed,
            covered_from_ms,
        })
    }

    /// `link` moved onto this listing's conversations URL, when it names the message list of
    /// `conversation_id` on a chat service host: the chatsvc proxy (`/api/chatsvc/<region>/v1/…`
    /// on teams.cloud.microsoft or teams.microsoft.com) or a regional `*.msg.teams.microsoft.com`
    /// (`/v1/…`). The query stays as the service sent it; the request always goes to this
    /// listing's host, so the token never leaves it. `None` (logged without ids or query) for
    /// anything else, and for `\`, `.` or `..` anywhere in the path, also percent-encoded.
    fn older_page_url(&self, conversation_id: &str, link: &str) -> Option<String> {
        let query = match page_query(PageTarget::Messages(conversation_id), link) {
            Ok(query) => query,
            Err(shape) => {
                log::debug!("chat history: older-page link not followed ({shape})");
                return None;
            }
        };
        let mut url = format!(
            "{}/{}/messages",
            self.conversations_url(),
            encode(conversation_id)
        );
        // Older pages come in the same message shape as the newest one.
        let query = match query {
            Some(query) if has_view(&query) => query,
            Some(query) if !query.is_empty() => format!("{query}&{VIEW}"),
            _ => VIEW.to_owned(),
        };
        url.push('?');
        url.push_str(&query);
        Some(url)
    }

    pub async fn message(&self, conversation_id: &str, message_id: &str) -> Result<Value> {
        let url = format!(
            "{}/{}/messages/{}?{VIEW}",
            self.conversations_url(),
            encode(conversation_id),
            encode(message_id)
        );
        self.get(&url).await
    }

    async fn get(&self, url: &str) -> Result<Value> {
        let answer = self.transport.send(Request::get(url)).await?;
        ensure_success(&answer)?;
        Ok(answer.body)
    }
}

const REGIONAL_HOST_SUFFIXES: [&str; 2] = [".msg.teams.microsoft.com", ".msg.teams.microsoft.us"];
const PROXY_HOSTS: [&str; 6] = [
    "teams.cloud.microsoft",
    "teams.cloud.microsoft.mcas.ms",
    "teams.microsoft.com",
    "teams.microsoft.com.mcas.ms",
    "gov.teams.microsoft.us",
    "dod.teams.microsoft.us",
];

enum PageTarget<'a> {
    Messages(&'a str),
    Members(&'a str),
}

/// The query of a page link for the same collection, or, when the link is
/// not followed, a description of its host and path shape without ids, tokens or query.
fn page_query(target: PageTarget<'_>, link: &str) -> std::result::Result<Option<String>, String> {
    // The parser would read `\` as `/`, drop tabs and newlines, and resolve dot segments: judge
    // the link as sent.
    let raw_path = raw_path(link);
    if link.contains(|c: char| c == '\\' || c.is_ascii_control() || c.is_whitespace())
        || raw_path.split('/').any(unsafe_segment)
    {
        return Err("escaping path".to_owned());
    }
    let parsed = url::Url::parse(link).map_err(|_| "unparsable".to_owned())?;
    // The parser lowercases the host and drops an explicit default port.
    let host = parsed.host_str().unwrap_or_default();
    let shape = || {
        let segments: Vec<&str> = parsed
            .path_segments()
            .into_iter()
            .flatten()
            .map(|segment| match segment {
                "api" | "chatsvc" | "v1" | "users" | "ME" | "conversations" | "messages" => segment,
                _ => "*",
            })
            .collect();
        format!("host {host}, path /{}", segments.join("/"))
    };
    if parsed.scheme() != "https"
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(shape());
    }
    let segments: Vec<&str> = parsed.path_segments().into_iter().flatten().collect();
    let tail = if PROXY_HOSTS.contains(&host) {
        match segments.as_slice() {
            ["api", "chatsvc", region, "v1", rest @ ..] if !region.is_empty() => rest,
            _ => return Err(shape()),
        }
    } else if REGIONAL_HOST_SUFFIXES
        .iter()
        .any(|suffix| host.ends_with(suffix) && host.len() > suffix.len())
    {
        match segments.as_slice() {
            ["v1", rest @ ..] => rest,
            _ => return Err(shape()),
        }
    } else {
        return Err(shape());
    };
    let (expected, conversation) = match (target, tail) {
        (PageTarget::Messages(id), ["users", me, "conversations", conversation, "messages"])
            if me.eq_ignore_ascii_case("me") =>
        {
            (id, conversation)
        }
        (PageTarget::Members(id), ["threads", conversation, "members"]) => (id, conversation),
        _ => return Err(shape()),
    };
    let named = percent_decode_str(conversation).decode_utf8().ok();
    if named.as_deref() != Some(expected) {
        return Err(shape());
    }
    Ok(parsed.query().map(str::to_owned))
}

/// `query` names a `view` already.
fn has_view(query: &str) -> bool {
    query.split('&').any(|pair| {
        pair.split('=')
            .next()
            .is_some_and(|key| key.eq_ignore_ascii_case("view"))
    })
}

/// The path of `link` as written, between the authority and the query or fragment.
fn raw_path(link: &str) -> &str {
    let after_scheme = link.split_once("://").map_or(link, |(_, rest)| rest);
    let path_and_rest = after_scheme
        .find(['/', '?', '#'])
        .map_or("", |at| &after_scheme[at..]);
    path_and_rest.split(['?', '#']).next().unwrap_or_default()
}

/// `.`, `..` or a backslash, also percent-encoded (once or twice).
fn unsafe_segment(segment: &str) -> bool {
    let once = percent_decode_str(segment).decode_utf8_lossy();
    let twice = percent_decode_str(&once).decode_utf8_lossy().into_owned();
    [segment, once.as_ref(), twice.as_str()]
        .into_iter()
        .any(|form| form == "." || form == ".." || form.contains('\\'))
}

fn arrival_ms(message: &Value) -> Option<i64> {
    crate::json_id::id_text(message.get("id")?)?.parse().ok()
}

/// When the message last changed: its `version`, else its arrival.
pub(crate) fn change_ms(message: &Value) -> Option<i64> {
    message
        .get("version")
        .and_then(crate::json_id::id_text)
        .and_then(|version| version.parse().ok())
        .or_else(|| arrival_ms(message))
}

/// One entry per message id, the newest version, in the order the ids first appear.
fn newest_versions(listed: Vec<Value>) -> Vec<Value> {
    let mut kept: Vec<Value> = Vec::with_capacity(listed.len());
    let mut positions: HashMap<String, usize> = HashMap::new();
    for message in listed {
        let Some(id) = message.get("id").and_then(crate::json_id::id_text) else {
            kept.push(message);
            continue;
        };
        match positions.get(&id) {
            Some(&at) => {
                if change_ms(&message) > change_ms(&kept[at]) {
                    kept[at] = message;
                }
            }
            None => {
                positions.insert(id, kept.len());
                kept.push(message);
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use serde_json::json;
    use session::ApiResponse;

    use super::*;

    struct Canned {
        answers: Mutex<VecDeque<Value>>,
        requests: Mutex<Vec<String>>,
    }

    impl MessageTransport for &Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.requests.lock().unwrap().push(request.url.clone());
            Ok(ApiResponse {
                status: 200,
                body: self.answers.lock().unwrap().pop_front().unwrap_or_default(),
                retry_after: None,
            })
        }
    }

    fn canned(answers: Vec<Value>) -> Canned {
        Canned {
            answers: Mutex::new(answers.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    #[tokio::test]
    async fn a_posted_message_is_found_by_its_client_id_on_an_older_page() {
        let older = "https://emea.ng.msg.teams.microsoft.com/v1/users/ME/conversations/19%3Ac/messages?startTime=1&syncState=a";
        let transport = canned(vec![
            json!({"messages":[{"id":"9","clientmessageid":"1"}],"_metadata":{"backwardLink":older}}),
            json!({"messages":[{"id":"8","clientmessageid":"2"}]}),
        ]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let found = listing.find_posted("19:c", "2").await.unwrap();
        assert_eq!(found.as_deref(), Some("8"));
        let transport = canned(vec![json!({"messages":[{"id":"9","clientmessageid":"1"}]})]);
        let listing = ChatListing::with_transport(&transport, "emea");
        assert_eq!(listing.find_posted("19:c", "2").await.unwrap(), None);
    }

    #[tokio::test]
    async fn channel_roster_follows_member_pages_on_the_original_proxy() {
        let transport = canned(vec![
            json!({"members":[{"id":"8:orgid:self"}],"nextLink":"https://emea.ng.msg.teams.microsoft.com/v1/threads/19%3Ach/members?skip=1"}),
            json!({"members":[{"id":"8:orgid:other"}]}),
        ]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let members = listing.channel_members("19:ch").await.unwrap();
        assert_eq!(
            members,
            [json!({"id":"8:orgid:self"}), json!({"id":"8:orgid:other"})]
        );
        let urls = transport.requests.lock().unwrap();
        assert_eq!(
            urls[1],
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/threads/19%3Ach/members?skip=1"
        );
    }

    #[tokio::test]
    async fn channel_roster_rejects_links_to_another_thread_instead_of_returning_partial_results() {
        let transport = canned(vec![
            json!({"members":[{"id":"8:orgid:self"}],"nextLink":"https://emea.ng.msg.teams.microsoft.com/v1/threads/other/members?skip=1"}),
        ]);
        let listing = ChatListing::with_transport(&transport, "emea");
        assert!(listing.channel_members("private").await.is_err());
        assert_eq!(transport.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_page_links_to_older_conversations() {
        let transport = canned(vec![json!({
            "conversations": [{"id": "19:a@thread.v2"}],
            "_metadata": {"backwardLink": "https://next"},
        })]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let page = listing.page(&listing.first_page_url(50)).await.unwrap();
        assert_eq!(page.conversations.len(), 1);
        assert_eq!(page.next_url.as_deref(), Some("https://next"));
        assert_eq!(
            transport.requests.lock().unwrap()[0],
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations?view=msnp24Equivalent&pageSize=50"
        );
    }

    const NOTES_LIST: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages";

    #[tokio::test]
    async fn the_newest_page_is_the_plain_list_and_older_pages_follow_the_link() {
        let transport = canned(vec![
            json!({
                "messages": [{"id": "3000"}, {"id": "2000"}],
                "_metadata": {"backwardLink": format!("{NOTES_LIST}?startTime=1&syncState=abc&pageSize=50")},
            }),
            json!({"messages": [{"id": "1000"}], "_metadata": {}}),
        ]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let newest = listing.messages("48:notes", 50).await.unwrap();
        assert_eq!(newest.messages.len(), 2);
        assert_eq!(newest.covered_from_ms, Some(2000));
        let link = newest.older_link.unwrap();
        // The service's query as sent, with the newest page's message shape added.
        assert_eq!(
            link,
            format!("{NOTES_LIST}?startTime=1&syncState=abc&pageSize=50&{VIEW}")
        );

        let older = listing.messages_at("48:notes", &link).await.unwrap();
        assert_eq!(older.messages, vec![json!({"id": "1000"})]);
        assert_eq!(older.older_link, None);
        let requests = transport.requests.lock().unwrap();
        assert_eq!(
            requests[0],
            format!("{NOTES_LIST}?view=msnp24Equivalent&pageSize=50&startTime=1")
        );
        assert_eq!(requests[1], link);
    }

    #[tokio::test]
    async fn a_link_on_the_regional_host_is_followed_through_the_listing_url() {
        let transport = canned(vec![json!({
            "messages": [{"id": "2000"}],
            "_metadata": {"backwardLink": "https://emea.ng.msg.teams.microsoft.com/v1/users/ME/conversations/19%3Aabc%40thread.v2/messages?startTime=1&syncState=xyz"},
        })]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let page = listing.messages("19:abc@thread.v2", 50).await.unwrap();
        assert_eq!(
            page.older_link.as_deref(),
            Some(
                "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/19%3Aabc%40thread.v2/messages?startTime=1&syncState=xyz&view=msnp24Equivalent"
            )
        );
    }

    #[tokio::test]
    async fn a_link_to_another_host_or_conversation_is_not_followed() {
        let foreign = [
            "https://evil.example/v1/users/ME/conversations/48%3Anotes/messages?syncState=a",
            "https://evil.example/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages",
            "http://emea.ng.msg.teams.microsoft.com/v1/users/ME/conversations/48%3Anotes/messages",
            "https://emea.ng.msg.teams.microsoft.com.evil.example/v1/users/ME/conversations/48%3Anotes/messages",
            "https://user@emea.ng.msg.teams.microsoft.com/v1/users/ME/conversations/48%3Anotes/messages",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/19%3Aother%40thread.v2/messages?syncState=a",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/properties",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotesx/messages",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages/../../19%3Aother%40thread.v2/messages",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages/%2e%2e/x",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/./messages",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages/%252e%252e",
            "https://teams.cloud.microsoft\\api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes%5cmessages",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes%255Cmessages",
            "https://teams.cloud.microsoft:8443/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages",
            "https://teams.cloud.microsoft/v1/users/ME/conversations/48%3Anotes/messages",
            "https://emea.ng.msg.teams.microsoft.com/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages",
            "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations/48%3Anotes/messages/123",
        ];
        for link in foreign {
            let transport = canned(vec![json!({
                "messages": [{"id": "2000"}],
                "_metadata": {"backwardLink": link},
            })]);
            let listing = ChatListing::with_transport(&transport, "emea");
            let page = listing.messages("48:notes", 50).await.unwrap();
            assert_eq!(page.older_link, None, "{link}");
            // Not followed is not the end: older messages exist, the link is just not ours.
            assert!(page.older_unfollowed, "{link}");
            assert!(
                matches!(
                    listing.messages_at("48:notes", link).await,
                    Err(Error::StaleLink(_))
                ),
                "{link}"
            );
            assert_eq!(transport.requests.lock().unwrap().len(), 1, "{link}");
        }
    }

    #[tokio::test]
    async fn a_page_without_a_link_ends_the_history_and_an_empty_page_with_one_does_not() {
        let link = format!("{NOTES_LIST}?syncState=b");
        let transport = canned(vec![
            json!({"messages": [{"id": "1000"}], "_metadata": {}}),
            json!({"messages": [], "_metadata": {"backwardLink": link.clone()}}),
        ]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let end = listing.messages("48:notes", 50).await.unwrap();
        assert_eq!(end.older_link, None);
        assert!(!end.older_unfollowed);
        let empty = listing.messages("48:notes", 50).await.unwrap();
        assert!(empty.messages.is_empty());
        assert_eq!(empty.older_link, Some(format!("{link}&{VIEW}")));
        assert_eq!(empty.covered_from_ms, None);
    }

    #[tokio::test]
    async fn links_on_any_chat_service_host_or_region_are_followed_through_the_listing_url() {
        let expected = format!("{NOTES_LIST}?startTime=1&syncState=s&{VIEW}");
        let accepted = [
            "https://teams.microsoft.com/api/chatsvc/amer/v1/users/ME/conversations/48%3Anotes/messages?startTime=1&syncState=s",
            "https://TEAMS.Cloud.Microsoft:443/api/chatsvc/apac/v1/users/ME/conversations/48%3anotes/messages?startTime=1&syncState=s",
            "https://AMER-02.NG.msg.teams.microsoft.com/v1/users/ME/conversations/48:notes/messages?startTime=1&syncState=s#ignored",
        ];
        for link in accepted {
            let transport = canned(vec![json!({
                "messages": [{"id": "2000"}],
                "_metadata": {"backwardLink": link},
            })]);
            let listing = ChatListing::with_transport(&transport, "emea");
            let page = listing.messages("48:notes", 50).await.unwrap();
            assert_eq!(
                page.older_link.as_deref(),
                Some(expected.as_str()),
                "{link}"
            );
            assert!(!page.older_unfollowed, "{link}");
        }
    }

    #[tokio::test]
    async fn a_link_back_to_the_same_page_is_not_followed() {
        let link = format!("{NOTES_LIST}?syncState=same");
        let transport = canned(vec![json!({
            "messages": [{"id": "1000"}],
            "_metadata": {"backwardLink": link.clone()},
        })]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let page = listing.messages_at("48:notes", &link).await.unwrap();
        assert_eq!(page.older_link, None);
    }

    #[tokio::test]
    async fn a_message_listed_twice_keeps_its_newest_version_and_edits_do_not_move_the_boundary() {
        let transport = canned(vec![json!({
            "messages": [
                {"id": "1000", "version": "5000", "content": "edited"},
                {"id": "4000", "version": "4000"},
                {"id": "1000", "version": "1000", "content": "original"},
                {"id": "3000"},
            ],
            "_metadata": {},
        })]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let page = listing.messages("48:notes", 50).await.unwrap();
        let contents: Vec<(&str, Option<&str>)> = page
            .messages
            .iter()
            .map(|message| (message["id"].as_str().unwrap(), message["content"].as_str()))
            .collect();
        assert_eq!(
            contents,
            [("1000", Some("edited")), ("4000", None), ("3000", None)]
        );
        assert_eq!(page.covered_from_ms, Some(3000));
    }

    #[tokio::test]
    async fn an_older_link_keeps_its_view_and_gets_one_when_it_has_none() {
        let with_view = format!("{NOTES_LIST}?view=supportsMessageProperties&syncState=v");
        let transport = canned(vec![
            json!({"messages": [{"id": "2000"}], "_metadata": {"backwardLink": with_view.clone()}}),
            json!({"messages": [{"id": "2000"}], "_metadata": {"backwardLink": NOTES_LIST}}),
        ]);
        let listing = ChatListing::with_transport(&transport, "emea");
        let page = listing.messages("48:notes", 50).await.unwrap();
        assert_eq!(page.older_link, Some(with_view));
        let page = listing.messages("48:notes", 50).await.unwrap();
        assert_eq!(page.older_link, Some(format!("{NOTES_LIST}?{VIEW}")));
    }

    #[test]
    fn a_view_key_is_found_in_any_case() {
        assert!(has_view("syncState=a&View=x"));
        assert!(has_view("VIEW=x"));
        assert!(!has_view("syncState=view&preview=1"));
    }

    #[tokio::test]
    async fn an_older_page_without_a_message_list_is_a_stale_link() {
        let link = format!("{NOTES_LIST}?syncState=gone&{VIEW}");
        let transport = canned(vec![json!({"errorCode": 0}), json!({"errorCode": 0})]);
        let listing = ChatListing::with_transport(&transport, "emea");
        assert!(matches!(
            listing.messages_at("48:notes", &link).await,
            Err(Error::StaleLink(_))
        ));
        // The newest page without a list stays an unexpected answer.
        assert!(matches!(
            listing.messages("48:notes", 50).await,
            Err(Error::UnexpectedAnswer(_))
        ));
    }

    #[test]
    fn parses_channel_moderator_ids_from_direct_and_member_properties() {
        let rows = [
            json!({"id": "8:orgid:u1", "isModerator": true}),
            json!({"id": "8:orgid:u2", "memberProperties": {"isModerator": true}}),
            json!({"id": "8:orgid:u3", "isModerator": false}),
            json!({"id": "8:orgid:u4"}),
        ];
        let ids = super::parse_channel_moderator_ids(&rows);
        assert_eq!(ids, ["u1".to_owned(), "u2".to_owned()].into());
    }
}

pub fn parse_channel_moderator_ids(rows: &[Value]) -> std::collections::HashSet<String> {
    rows.iter()
        .filter(|row| {
            let direct = row.get("isModerator").and_then(Value::as_bool) == Some(true);
            let nested = row
                .pointer("/memberProperties/isModerator")
                .and_then(Value::as_bool)
                == Some(true);
            direct || nested
        })
        .filter_map(|row| {
            let id = row.get("id").and_then(Value::as_str)?;
            Some(id.strip_prefix("8:orgid:").unwrap_or(id).to_owned())
        })
        .collect()
}

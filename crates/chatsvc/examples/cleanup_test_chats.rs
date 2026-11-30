//! Hides the "Native client test" meeting chats that live call tests leave behind (Teams' chat "Hide").
use chatsvc::{ChatListing, Conversations};
use serde_json::Value;
use session::{DEFAULT_ENDPOINT, Session};

const SUBJECT: &str = "Native client test";
const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 5;

#[tokio::main]
async fn main() {
    let endpoint = std::env::var("CDP_ENDPOINT").unwrap_or_else(|_| DEFAULT_ENDPOINT.to_owned());
    let session = Session::connect(&endpoint).await.expect("browser");
    let listing = ChatListing::new(&session);
    let conversations = Conversations::new(&session);
    let mut url = Some(listing.first_page_url(PAGE_SIZE));
    let mut chat_ids = Vec::new();
    for _ in 0..MAX_PAGES {
        let Some(current) = url.take() else { break };
        let page = listing.page(&current).await.expect("conversation page");
        chat_ids.extend(
            page.conversations
                .iter()
                .filter(|chat| is_visible_test_chat(chat))
                .filter_map(|chat| chat["id"].as_str().map(str::to_owned)),
        );
        url = page.next_url;
    }
    let now = chrono::Utc::now().timestamp_millis();
    for chat_id in &chat_ids {
        conversations
            .set_hidden_at(chat_id, Some(now))
            .await
            .expect("hide");
    }
    println!("hid {} test meeting chat(s)", chat_ids.len());
}

fn is_visible_test_chat(chat: &Value) -> bool {
    let topic = chat
        .pointer("/threadProperties/topic")
        .and_then(Value::as_str);
    let hidden_at = chat
        .pointer("/properties/unpinnedTime")
        .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()));
    let last_message_ms = chat
        .pointer("/lastMessage/originalarrivaltime")
        .and_then(Value::as_str)
        .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
        .map(|time| time.timestamp_millis());
    topic == Some(SUBJECT)
        && match (hidden_at, last_message_ms) {
            (Some(hidden), Some(last)) => last > hidden,
            (Some(_), None) => false,
            (None, _) => true,
        }
}

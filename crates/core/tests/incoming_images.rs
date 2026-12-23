use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use graph::Graph;
use serde_json::{Value, json};
use session::{
    App, BoxFuture, Diagnosis, OpenedTab, Scope, Session, SessionConfig, TabChannel, Transport,
};
use teams_core::Remote;

const IMAGE: &str = "https://eu-api.asm.skype.com/v1/objects/0-test/views/imgo";
const PROXY_IMAGE: &str =
    "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-test/views/imgo";
const HOLD: &str = "return 'held chat sync';";

struct Pages {
    image_replies: Arc<Mutex<VecDeque<Value>>>,
}

impl Transport for Pages {
    fn check(&self) -> BoxFuture<'_, session::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn open(&self, app: App, events: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
        assert_eq!(app, App::Teams);
        let mut tab = TabChannel::new(events);
        let replies = self.image_replies.clone();
        Box::pin(async move {
            tokio::spawn(async move {
                while let Some(call) = tab.commands.recv().await {
                    let expression = call.params["expression"].as_str().unwrap();
                    if expression.contains(HOLD) {
                        std::future::pending::<()>().await;
                    }
                    assert!(expression.contains(IMAGE) || expression.contains(PROXY_IMAGE));
                    let reply = replies
                        .lock()
                        .unwrap()
                        .pop_front()
                        .expect("unexpected image request");
                    call.respond(Ok(json!({"result":{"value":reply}})));
                }
            });
            Ok(Some((tab.control, tab.events)))
        })
    }

    fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn diagnose(
        &self,
        _apps: &'static [session::App],
    ) -> BoxFuture<'_, session::Result<Diagnosis>> {
        Box::pin(async { Ok(Diagnosis::default()) })
    }
}

async fn graph_with(replies: Vec<Value>) -> (Graph, Arc<Mutex<VecDeque<Value>>>) {
    let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
    let pages = Pages {
        image_replies: replies.clone(),
    };
    let session = Session::with_transport(Arc::new(pages), SessionConfig::default())
        .await
        .unwrap();
    (Graph::new(session), replies)
}

#[tokio::test]
async fn a_new_image_loads_while_chat_sync_is_stalled() {
    let (graph, replies) = graph_with(vec![
        json!({"status":404}),
        json!({"status":200,"body":{"base64":"AQID","contentType":"image/png"}}),
    ])
    .await;
    let scope = Scope::graph("Chat.Read");
    let mut sync = std::pin::pin!(graph.session().run_with_token(
        App::Teams,
        &scope,
        HOLD,
        &Value::Null,
        false,
        false
    ));
    assert!(sync.as_mut().now_or_never().is_none());
    let photo = tokio::time::timeout(Duration::from_secs(5), graph.hosted_content(IMAGE))
        .await
        .expect("image blocked by chat sync")
        .unwrap();
    assert_eq!(photo.bytes, [1, 2, 3]);
    assert_eq!(photo.content_type, "image/png");
    assert!(replies.lock().unwrap().is_empty());
    assert!(sync.as_mut().now_or_never().is_none());
}

#[tokio::test]
async fn graph_wrapped_proxy_images_retry_publication_on_the_proxy_route() {
    use base64::Engine as _;
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(format!("id=x,type=1,url={PROXY_IMAGE}"));
    let url = format!(
        "https://graph.microsoft.com/v1.0/chats/example/messages/1/hostedContents/{encoded}/$value"
    );
    let (graph, replies) = graph_with(vec![
        json!({"results":[{"status":404, "body":""}]}),
        json!({"results":[{"status":200, "body":{"base64":"AQID","contentType":"image/png"}}]}),
    ])
    .await;
    assert_eq!(graph.hosted_content(&url).await.unwrap().bytes, [1, 2, 3]);
    assert!(replies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn permanent_failures_and_server_backoff_skip_fast_retries() {
    for reply in [
        json!({"status":403}),
        json!({"status":503,"retryAfter":"120"}),
        json!({"status":429}),
    ] {
        let (graph, replies) = graph_with(vec![reply, json!({"status":200})]).await;
        assert!(graph.hosted_content(IMAGE).await.is_err());
        assert_eq!(replies.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_missing_image_stops_after_two_retries() {
    let (graph, replies) = graph_with(vec![json!({"status":404}); 3]).await;
    assert!(graph.hosted_content(IMAGE).await.is_err());
    assert!(replies.lock().unwrap().is_empty());
}

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use session::{
    App, BoxFuture, Diagnosis, OpenedTab, Session, SessionConfig, TabChannel, TabControl, Transport,
};

use super::{DriveEntry, DriveFolder, Error, Graph, LibraryTransfer, Result};

const SOURCE: &str = "https://graph.microsoft.com/v1.0/drives/source/items/parent:/Report.docx";
const TARGET: &str = "https://graph.microsoft.com/v1.0/drives/destination/items/folder";
const TARGET_FILE: &str =
    "https://graph.microsoft.com/v1.0/drives/destination/items/folder:/Report.docx";
const COPY: &str = "https://graph.microsoft.com/v1.0/drives/source/items/original/copy?%40microsoft.graph.conflictBehavior=fail";
const MONITOR: &str = "https://example.1drv.com/monitor/demo";

// Only synthetic page responses. The transport cannot contact a browser or any server.
struct CopyTab(TabControl);

impl Transport for CopyTab {
    fn check(&self) -> BoxFuture<'_, session::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn open(
        &self,
        app: App,
        with_events: bool,
    ) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
        assert_eq!(app, App::Teams);
        assert!(!with_events);
        Box::pin(async { Ok(Some((self.0.clone(), None))) })
    }

    fn wake(&self, _app: App) -> BoxFuture<'_, session::Result<()>> {
        panic!("copy fixture must not reload the app")
    }

    fn diagnose(&self, _apps: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
        panic!("copy fixture must not diagnose a login")
    }
}

struct Step {
    method: &'static str,
    url: &'static str,
    status: u16,
    body: Value,
    delay: Duration,
    retry_after: Option<&'static str>,
}

impl Step {
    fn get(url: &'static str, status: u16, body: Value) -> Self {
        Self {
            method: "GET",
            url,
            status,
            body,
            delay: Duration::ZERO,
            retry_after: None,
        }
    }

    fn monitor(status: u16, body: Value) -> Self {
        Self::get(MONITOR, status, body)
    }

    fn late(self) -> Self {
        Self {
            delay: Duration::from_secs(130),
            ..self
        }
    }
}

fn destination_file(id: &str) -> Value {
    json!({
        "id": id, "name": "Report.docx", "file": {}, "eTag": "v1",
        "parentReference": {"driveId": "destination", "id": "folder"}
    })
}

async fn copy_fixture(receipt: Value, follow_up: Vec<Step>) -> (Result<()>, Duration) {
    let source_file = json!({
        "id": "original", "name": "Report.docx", "file": {}, "eTag": "v1",
        "parentReference": {"driveId": "source", "id": "parent"}
    });
    let parent = DriveFolder {
        drive_id: "source".into(),
        item_id: "parent".into(),
    };
    let target = DriveFolder {
        drive_id: "destination".into(),
        item_id: "folder".into(),
    };
    let entry: DriveEntry = serde_json::from_value(source_file.clone()).unwrap();
    let mut tab = TabChannel::new(false);
    let session = Session::with_transport(
        Arc::new(CopyTab(tab.control.clone())),
        SessionConfig {
            native_http: false,
            apps: &[App::Teams],
            evaluate_timeout: Duration::from_secs(240),
            max_retry_wait: Duration::from_secs(180),
            ..SessionConfig::default()
        },
    )
    .await
    .unwrap();
    let graph = Graph::new(session);
    let mut steps = vec![
        Step::get(SOURCE, 200, source_file.clone()),
        Step::get(
            TARGET,
            200,
            json!({
                "id": "folder", "name": "Destination", "folder": {},
                "parentReference": {"driveId": "destination", "id": "root-folder"}
            }),
        ),
        Step::get(TARGET_FILE, 404, Value::Null),
        Step::get(SOURCE, 200, source_file),
        Step {
            method: "POST",
            ..Step::get(COPY, 202, receipt)
        },
    ];
    steps.extend(follow_up);
    let copy = async {
        let start = tokio::time::Instant::now();
        let result = graph
            .transfer_library_item(&parent, &entry, &target, LibraryTransfer::Copy)
            .await;
        (result, start.elapsed())
    };
    let serve = async {
        for step in steps {
            let mut command = tab.commands.recv().await.expect("expected copy request");
            assert_eq!(command.method, "Runtime.evaluate");
            let expression = command.params["expression"].as_str().unwrap();
            let offset = expression.rfind(")({").unwrap() + 2;
            let payload: Value =
                serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
            let requests = payload["requests"].as_array().unwrap();
            assert_eq!(requests.len(), 1);
            let request = &requests[0];
            assert_eq!(request["url"], step.url);
            assert_eq!(request["method"], step.method);
            assert_eq!(request["anonymous"], step.url == MONITOR);
            assert_eq!(request["noRedirects"], step.url == MONITOR);
            assert_eq!(request["bodyTokens"], json!([]));
            assert_eq!(payload["forceRefresh"], false);
            if step.method == "POST" {
                let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
                assert_eq!(
                    body,
                    json!({"parentReference": {"driveId": "destination", "id": "folder"}})
                );
            }
            assert!(command.begin_dispatch());
            if !step.delay.is_zero() {
                tokio::time::sleep(step.delay).await;
            }
            command.respond(Ok(json!({
                "result": {"value": {"results": [{
                    "status": step.status,
                    "body": step.body,
                    "retryAfter": step.retry_after
                }]}}
            })));
        }
    };
    // A missing step, unexpected retry or hang must fail, not turn into a matching timeout.
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(300), async {
        tokio::join!(copy, serve)
    })
    .await
    .expect("scripted copy did not finish");
    assert!(matches!(
        tab.commands.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    outcome
}

fn assert_copy_deadline((result, elapsed): (Result<()>, Duration)) {
    assert!(
        matches!(result, Err(Error::LibraryOperation(ref message)) if message == "copy may still be running; refresh the destination before retrying"),
        "{result:?}"
    );
    assert!(
        elapsed >= Duration::from_secs(120) && elapsed < Duration::from_secs(121),
        "{elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn copy_flow_deadline_includes_an_in_flight_monitor_request() {
    assert_copy_deadline(
        copy_fixture(
            json!({"location": MONITOR}),
            vec![Step::monitor(200, json!({"status": "inProgress"})).late()],
        )
        .await,
    );
}

#[tokio::test(start_paused = true)]
async fn copy_flow_deadline_includes_session_retry_wait() {
    assert_copy_deadline(
        copy_fixture(
            json!({"location": MONITOR}),
            vec![Step {
                retry_after: Some("150"),
                ..Step::monitor(429, Value::Null)
            }],
        )
        .await,
    );
}

#[tokio::test(start_paused = true)]
async fn copy_flow_deadline_includes_destination_verification() {
    assert_copy_deadline(
        copy_fixture(
            json!({"location": MONITOR}),
            vec![
                Step::monitor(200, json!({"status": "completed", "resourceId": "copy-id"})),
                Step::get(TARGET_FILE, 200, destination_file("copy-id")).late(),
            ],
        )
        .await,
    );
}

#[tokio::test(start_paused = true)]
async fn copy_flow_requires_a_confirmed_destination_after_a_queued_response() {
    for id in ["copy-id", "unrelated-id"] {
        let (result, elapsed) = copy_fixture(
            json!({"location": MONITOR}),
            vec![
                Step::monitor(202, Value::Null),
                Step::monitor(200, json!({"status": "completed", "resourceId": "copy-id"})),
                Step::get(TARGET_FILE, 200, destination_file(id)),
            ],
        )
        .await;
        if id == "copy-id" {
            result.unwrap();
        } else {
            assert!(
                matches!(result, Err(Error::LibraryOperation(ref message)) if message == "copy completion could not be verified at the destination"),
                "{result:?}"
            );
        }
        assert!(elapsed < Duration::from_secs(120));
    }
}

#[tokio::test(start_paused = true)]
async fn copy_flow_missing_location_stays_unconfirmed_without_polling() {
    let (result, _) = copy_fixture(Value::Null, Vec::new()).await;
    assert!(
        matches!(result, Err(Error::LibraryOperation(ref message)) if message == "copy was submitted but its completion cannot be verified; refresh the destination"),
        "{result:?}"
    );
}

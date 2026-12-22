use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

async fn copy_fixture(receipt: Value, follow_up: Vec<Step>) -> (Result<bool>, Duration) {
    transfer_fixture(Some(LibraryTransfer::Copy), receipt, follow_up, None).await
}

// Cancel immediately before a scripted response reaches the adapter, after the GET
// was dispatched. The fixture checks that no unexpected mutation is ever queued.
async fn transfer_fixture(
    action: Option<LibraryTransfer>,
    receipt: Value,
    follow_up: Vec<Step>,
    cancel_at: Option<usize>,
) -> (Result<bool>, Duration) {
    let source_file = json!({
        "id": "original", "name": "Report.docx", "file": {}, "eTag": "v1",
        "parentReference": {"driveId": "source", "id": "parent"}
    });
    let parent = DriveFolder {
        drive_id: "source".into(),
        item_id: "parent".into(),
    };
    let target_drive = if action == Some(LibraryTransfer::Move) {
        "source"
    } else {
        "destination"
    };
    let target = DriveFolder {
        drive_id: target_drive.into(),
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
    let mut steps = vec![Step::get(SOURCE, 200, source_file.clone())];
    if let Some(action) = action {
        let (target_url, target_file) = if action == LibraryTransfer::Move {
            (
                "https://graph.microsoft.com/v1.0/drives/source/items/folder",
                "https://graph.microsoft.com/v1.0/drives/source/items/folder:/Report.docx",
            )
        } else {
            (TARGET, TARGET_FILE)
        };
        steps.extend([
            Step::get(
                target_url,
                200,
                json!({
                    "id": "folder", "name": "Destination", "folder": {},
                    "parentReference": {"driveId": target_drive, "id": "root-folder"}
                }),
            ),
            Step::get(target_file, 404, Value::Null),
        ]);
        if action == LibraryTransfer::Copy {
            steps.extend([
                Step::get(SOURCE, 200, source_file),
                Step {
                    method: "POST",
                    ..Step::get(COPY, 202, receipt)
                },
            ]);
        }
    }
    steps.extend(follow_up);
    // For pre-submission cancellation expect no further calls. For post-submission
    // cancellation keep polling and verify the destination.
    if let Some(index) = cancel_at
        && (action != Some(LibraryTransfer::Copy) || index < 4)
    {
        steps.truncate(index + 1);
    }
    let cancelled = AtomicBool::new(false);
    let copy = async {
        let start = tokio::time::Instant::now();
        let result = if let Some(action) = action {
            graph
                .transfer_library_item(&parent, &entry, &target, action, &cancelled)
                .await
        } else {
            graph.delete_library_item(&parent, &entry, &cancelled).await
        };
        (result, start.elapsed())
    };
    let serve = async {
        for (index, step) in steps.into_iter().enumerate() {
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
            if cancel_at == Some(index) {
                cancelled.store(true, Ordering::Relaxed);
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

fn assert_copy_deadline((result, elapsed): (Result<bool>, Duration)) {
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
            assert!(result.unwrap());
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

#[tokio::test(start_paused = true)]
async fn copy_flow_303_requires_completion_identity_and_destination_readback() {
    for id in ["copy-id", "different-id"] {
        let (result, _) = copy_fixture(
            json!({"location": MONITOR}),
            vec![
                Step::monitor(303, json!({"status": "completed", "resourceId": "copy-id"})),
                Step::get(TARGET_FILE, 200, destination_file(id)),
            ],
        )
        .await;
        if id == "copy-id" {
            assert!(result.unwrap());
        } else {
            assert!(
                matches!(result, Err(Error::LibraryOperation(ref message)) if message == "copy completion could not be verified at the destination"),
                "{result:?}"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn copy_flow_redirect_without_identity_stays_unconfirmed() {
    for (status, body) in [
        (303, Value::Null),
        (
            303,
            json!({"status": "inProgress", "resourceId": "copy-id"}),
        ),
        (303, json!({"status": "completed", "resourceId": " "})),
        (
            303,
            json!({"location": "https://example.invalid/never-follow"}),
        ),
        (302, json!({"status": "completed", "resourceId": "copy-id"})),
        (0, json!("redirect not exposed")),
    ] {
        let (result, _) = copy_fixture(
            json!({"location": MONITOR}),
            vec![Step::monitor(status, body)],
        )
        .await;
        assert!(
            matches!(result, Err(Error::LibraryOperation(ref message)) if message.contains("refresh the destination")),
            "{result:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn copy_flow_cancellation_during_final_preflight_prevents_post() {
    let (result, _) = transfer_fixture(
        Some(LibraryTransfer::Copy),
        json!({"location": MONITOR}),
        Vec::new(),
        Some(3),
    )
    .await;
    assert!(!result.unwrap());
}

#[tokio::test(start_paused = true)]
async fn copy_flow_cancellation_during_move_collision_lookup_prevents_patch() {
    let (result, _) = transfer_fixture(
        Some(LibraryTransfer::Move),
        Value::Null,
        Vec::new(),
        Some(2),
    )
    .await;
    assert!(!result.unwrap());
}

#[tokio::test(start_paused = true)]
async fn copy_flow_cancellation_during_delete_identity_lookup_prevents_delete() {
    let (result, _) = transfer_fixture(None, Value::Null, Vec::new(), Some(0)).await;
    assert!(!result.unwrap());
}

#[tokio::test(start_paused = true)]
async fn copy_flow_cancellation_after_copy_submission_preserves_confirmation() {
    let (result, _) = transfer_fixture(
        Some(LibraryTransfer::Copy),
        json!({"location": MONITOR}),
        vec![
            Step::monitor(303, json!({"status": "completed", "resourceId": "copy-id"})),
            Step::get(TARGET_FILE, 200, destination_file("copy-id")),
        ],
        Some(4),
    )
    .await;
    assert!(result.unwrap());
}

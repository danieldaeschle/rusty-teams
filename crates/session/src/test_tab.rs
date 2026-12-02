use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::app::App;
use crate::error::Result;
use crate::events::{TabChannel, TabCommand};
use crate::transport::{BoxFuture, Diagnosis, OpenedTab, Transport};

/// A Teams tab that answers each `Runtime.evaluate` with the next scripted value.
/// Without a value left the evaluation stays pending, like a stuck page.
#[derive(Default)]
pub(crate) struct ScriptedTab {
    answers: Arc<Mutex<VecDeque<Value>>>,
    expressions: Arc<Mutex<Vec<String>>>,
}

impl ScriptedTab {
    pub(crate) fn answering(answers: Vec<Value>) -> Arc<Self> {
        Arc::new(ScriptedTab {
            answers: Arc::new(Mutex::new(answers.into())),
            expressions: Arc::default(),
        })
    }

    pub(crate) fn push(&self, answer: Value) {
        self.answers.lock().unwrap().push_back(answer);
    }

    pub(crate) fn expressions(&self) -> Vec<String> {
        self.expressions.lock().unwrap().clone()
    }
}

/// One page answer with a single result.
pub(crate) fn page_result(status: u16, retry_after: Option<&str>) -> Value {
    json!({"results": [{"status": status, "body": null, "retryAfter": retry_after}]})
}

impl Transport for ScriptedTab {
    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn open(&self, app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            if app != App::Teams {
                return Ok(None);
            }
            let TabChannel {
                control,
                mut commands,
                ..
            } = TabChannel::new(false);
            let answers = self.answers.clone();
            let expressions = self.expressions.clone();
            tokio::spawn(async move {
                let mut stuck: Vec<TabCommand> = Vec::new();
                while let Some(command) = commands.recv().await {
                    if command.method != "Runtime.evaluate" {
                        command.respond(Ok(json!({})));
                        continue;
                    }
                    expressions.lock().unwrap().push(
                        command.params["expression"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    );
                    let next = answers.lock().unwrap().pop_front();
                    match next {
                        Some(value) => command.respond(Ok(json!({"result": {"value": value}}))),
                        None => stuck.push(command),
                    }
                }
            });
            Ok(Some((control, None)))
        })
    }

    fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn diagnose(&self) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async { Ok(Diagnosis::default()) })
    }
}

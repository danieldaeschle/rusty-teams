//! The names of the organization's sensitivity labels, for events and meetings that carry one.
use chatsvc::sensitivity_labels::{SensitivityLabel, list_sensitivity_labels};
use gpui_kit::Context;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::runtime;

#[derive(Default)]
pub struct SensitivityLabels {
    labels: Vec<SensitivityLabel>,
    requested: bool,
}

impl SensitivityLabels {
    pub fn get(&self, id: Uuid) -> Option<&SensitivityLabel> {
        self.labels.iter().find(|label| label.id == id)
    }
}

impl AppState {
    /// Reads the labels the first time something carries one. After a failure the next event or
    /// meeting with a label asks again.
    pub fn load_sensitivity_labels(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.sensitivity_labels.requested, true) {
            return;
        }
        if self.mode.demo {
            self.sensitivity_labels.labels = vec![SensitivityLabel {
                id: crate::call::demo::DEMO_SENSITIVITY_LABEL,
                name: "Staff only".to_owned(),
                parent: Some("Internal".to_owned()),
            }];
            cx.notify();
            return;
        }
        let Some(engine) = self.engine.clone() else {
            self.sensitivity_labels.requested = false;
            return;
        };
        let receiver =
            runtime::spawn(async move { list_sensitivity_labels(engine.remote().session()).await });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |state, cx| match result {
                Ok(Ok(labels)) => {
                    state.sensitivity_labels.labels = labels;
                    cx.notify();
                }
                Ok(Err(error)) => {
                    state.sensitivity_labels.requested = false;
                    state
                        .diagnostics
                        .record(format!("sensitivity labels not read: {error}"));
                }
                Err(_) => state.sensitivity_labels.requested = false,
            })
            .ok();
        })
        .detach();
    }

    /// The title of the running call, with the label behind it as in Teams.
    pub fn call_title(&self) -> Option<String> {
        let model = &self.call.as_ref()?.model;
        let label = model
            .capability
            .sensitivity_label
            .and_then(|id| self.sensitivity_labels.get(id));
        Some(match label {
            Some(SensitivityLabel {
                name,
                parent: Some(parent),
                ..
            }) => format!("{} ({parent} \\ {name})", model.title),
            Some(label) => format!("{} ({})", model.title, label.name),
            None => model.title.clone(),
        })
    }
}

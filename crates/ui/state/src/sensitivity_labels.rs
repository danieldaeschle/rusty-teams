//! The names of the organization's sensitivity labels, for events and meetings that carry one.
use calling::LabelChoice;
use chatsvc::sensitivity_labels::{
    LabelPolicy, SensitivityLabel, list_sensitivity_labels, read_label_policy,
};
use gpui_kit::Context;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::runtime;

#[derive(Default)]
pub struct SensitivityLabels {
    labels: Vec<SensitivityLabel>,
    pub policy: LabelPolicy,
    requested: bool,
}

impl SensitivityLabels {
    pub fn get(&self, id: Uuid) -> Option<&SensitivityLabel> {
        self.labels.iter().find(|label| label.id == id)
    }

    /// The labels the user may give an own meeting, the least sensitive first. Empty when the
    /// organization has none.
    pub fn for_own_meetings(&self) -> Vec<LabelChoice> {
        let mut choices: Vec<LabelChoice> = self
            .labels
            .iter()
            .filter(|label| label.for_own_meetings)
            .map(label_choice)
            .collect();
        choices.sort_by_key(|choice| choice.priority);
        choices
    }

    pub fn default_for_own_meetings(&self) -> Option<LabelChoice> {
        self.labels
            .iter()
            .find(|label| label.is_default && label.for_own_meetings)
            .map(label_choice)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_for_test(&mut self, labels: Vec<SensitivityLabel>, policy: LabelPolicy) {
        (self.labels, self.policy, self.requested) = (labels, policy, true);
    }
}

fn label_choice(label: &SensitivityLabel) -> LabelChoice {
    LabelChoice {
        id: label.id.to_string(),
        name: label.name.clone(),
        parent: label.parent.clone(),
        priority: label.priority,
    }
}

fn demo_labels() -> Vec<SensitivityLabel> {
    let label = |id: u128, name: &str, parent: Option<&str>, is_default| SensitivityLabel {
        id: Uuid::from_u128(100 + id),
        name: name.to_owned(),
        parent: parent.map(str::to_owned),
        priority: id as i64,
        for_own_meetings: true,
        is_default,
    };
    vec![
        SensitivityLabel {
            id: crate::call::demo::DEMO_SENSITIVITY_LABEL,
            priority: 4,
            ..label(4, "Staff only", Some("Internal"), true)
        },
        label(2, "Public", None, false),
        label(3, "With partners", Some("Internal"), false),
        label(5, "Confidential", None, false),
    ]
}

impl AppState {
    /// Reads the labels the first time something carries one. After a failure the next event or
    /// meeting with a label asks again.
    pub fn load_sensitivity_labels(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.sensitivity_labels.requested, true) {
            return;
        }
        if self.mode.demo {
            self.sensitivity_labels.labels = demo_labels();
            self.sensitivity_labels.policy.lowering_needs_reason = true;
            cx.notify();
            return;
        }
        let Some(engine) = self.engine.clone() else {
            self.sensitivity_labels.requested = false;
            return;
        };
        let receiver = runtime::spawn(async move {
            let session = engine.remote().session();
            tokio::try_join!(list_sensitivity_labels(session), async {
                Ok(read_label_policy(session).await)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |state, cx| match result {
                Ok(Ok((labels, policy))) => {
                    state.sensitivity_labels.labels = labels;
                    match policy {
                        Ok(policy) => state.sensitivity_labels.policy = policy,
                        Err(error) => state
                            .diagnostics
                            .record(format!("sensitivity label policy not read: {error}")),
                    }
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

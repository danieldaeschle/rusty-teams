use gpui_kit::Context;

use crate::app_state::AppState;
use crate::runtime;

impl AppState {
    pub fn refresh_recording_policy(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let read = runtime::spawn(async move { engine.recording_policy().await.ok() });
        cx.spawn(async move |this, cx| {
            let policy = read.await.ok().flatten();
            this.update(cx, |state, _| {
                let Some(policy) = policy else {
                    state.account_settings_failed = true;
                    return;
                };
                state.recording_policy = policy;
                if let Some(call) = state.call.as_mut() {
                    call.model.recording_policy = policy;
                }
            })
            .ok();
        })
        .detach();
    }

    /// Calls run on the home tenant's registration, also while a guest org is open.
    pub(crate) fn apply_recording_rights(&mut self) {
        let Some(call) = self.call.as_mut() else {
            return;
        };
        call.model.recording_policy = self.recording_policy;
        call.model.own_tenant = self
            .orgs
            .list
            .iter()
            .find(|org| !org.guest)
            .map(|org| org.id.clone());
    }
}

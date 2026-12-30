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

    pub(crate) fn apply_interpreters(&mut self) {
        let sign_language = self.sign_language();
        let interpreters = match sign_language.enabled {
            true => sign_language.interpreters,
            false => Vec::new(),
        };
        let changed = self
            .call
            .as_mut()
            .is_some_and(|call| call.model.set_interpreters(interpreters));
        if changed {
            self.sync_video_wants();
        }
    }

    /// Calls run on the home tenant's registration, also while a guest org is open.
    pub(crate) fn apply_recording_rights(&mut self) {
        self.apply_interpreters();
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

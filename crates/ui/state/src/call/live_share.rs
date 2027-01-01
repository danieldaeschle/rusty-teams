//! Answers the page of an app that keeps the people in a meeting in step, such as a video that
//! plays for everybody at the same time.

use app_base::task_dialog::sdk::{HostContext, LiveShareCall, LiveShareWish};
use calling::MeetingRole;
use gpui_kit::{Context, Task};
use serde_json::{Value, json};
use teams_core::{LiveSharePlace, LiveShareRequest};

use crate::app_state::AppState;
use crate::runtime;

const NOT_ANSWERED: &str = "30115";

/// The service names people by their bare id, for guests without its dashes.
fn belongs_to(mri: &str, user_id: &str) -> bool {
    !user_id.is_empty() && (mri.ends_with(user_id) || mri.ends_with(&user_id.replace('-', "")))
}

/// Teams tells an organizer that they present too, and names everybody without a role a guest.
fn role_names(role: Option<MeetingRole>) -> Value {
    match role {
        Some(MeetingRole::Organizer) => json!(["Organizer", "Presenter"]),
        Some(MeetingRole::Presenter) => json!(["Presenter"]),
        Some(MeetingRole::Attendee) => json!(["Attendee"]),
        None => json!(["Guest"]),
    }
}

impl AppState {
    /// Gives what the page is told, once the service has answered.
    pub fn answer_live_share(
        &self,
        page: &HostContext,
        call: LiveShareCall,
        cx: &mut Context<Self>,
    ) -> Task<Value> {
        let Some(engine) = self.engine.clone() else {
            return Task::ready(call.refuse(NOT_ANSWERED));
        };
        let meeting = self.meeting_for_apps(&page.conversation_id);
        let join_url = meeting.and_then(|meeting| {
            let join_url = meeting.pointer("/details/joinUrl")?.as_str()?;
            Some(join_url.to_owned())
        });
        let place = LiveSharePlace {
            app_id: page.app_id.clone(),
            origin: call.origin.clone(),
            chat_id: page.conversation_id.clone(),
            join_url,
            own_mri: format!("8:orgid:{}", page.user_id),
        };
        let request = match &call.wish {
            LiveShareWish::Servers => LiveShareRequest::Servers,
            LiveShareWish::Container => LiveShareRequest::Container,
            LiveShareWish::KeepContainer(id) => LiveShareRequest::KeepContainer(id.clone()),
            LiveShareWish::Token { container_id } => LiveShareRequest::Token {
                container_id: container_id.clone(),
                user_name: page.user_display_name.clone(),
            },
            LiveShareWish::Time => LiveShareRequest::Time,
            LiveShareWish::Register(client) => LiveShareRequest::Register(client.clone()),
            LiveShareWish::RolesOf(client) | LiveShareWish::PersonOf(client) => {
                LiveShareRequest::UserOf(client.clone())
            }
        };
        let (own_id, own_name) = (page.user_id.clone(), page.user_display_name.clone());
        let asking = runtime::spawn(async move { engine.live_share(&place, &request).await });
        cx.spawn(async move |this, cx| {
            let answer = match asking.await {
                Ok(Ok(answer)) => answer,
                Ok(Err(code)) => return call.refuse(&code),
                Err(_) => return call.refuse(NOT_ANSWERED),
            };
            let user_id = match &call.wish {
                LiveShareWish::Register(_) => own_id.clone(),
                LiveShareWish::RolesOf(_) | LiveShareWish::PersonOf(_) => {
                    answer.as_str().unwrap_or_default().to_owned()
                }
                _ => return call.answer(answer),
            };
            let is_own = belongs_to(&own_id, &user_id);
            let person = this.read_with(cx, |state, _| state.person_in_meeting(&user_id, is_own));
            let (role, name) = person.unwrap_or_default();
            let roles = role_names(role);
            if !matches!(call.wish, LiveShareWish::PersonOf(_)) {
                return call.answer(roles);
            }
            let mut person = json!({"userId": user_id, "roles": roles});
            if let Some(name) = if is_own { Some(own_name) } else { name } {
                person["displayName"] = name.into();
            }
            call.answer(person)
        })
    }

    fn person_in_meeting(
        &self,
        user_id: &str,
        is_own: bool,
    ) -> (Option<MeetingRole>, Option<String>) {
        let Some(call) = &self.call else {
            return Default::default();
        };
        if is_own {
            return (call.model.own_role, None);
        }
        let mut tiles = call.model.tiles.iter();
        let tile = tiles.find(|tile| belongs_to(&tile.mri, user_id));
        tile.map_or_else(Default::default, |tile| {
            (tile.role, Some(tile.name.clone()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{belongs_to, role_names};
    use calling::MeetingRole;

    #[test]
    fn the_id_of_the_service_finds_the_person() {
        let id = "00000000-0000-0000-0000-0000000000aa";
        assert!(belongs_to(&format!("8:orgid:{id}"), id));
        assert!(belongs_to(
            "8:teamsvisitor:000000000000000000000000000000aa",
            id
        ));
        assert!(!belongs_to(
            "8:orgid:00000000-0000-0000-0000-0000000000bb",
            id
        ));
        assert!(!belongs_to("8:orgid:x", ""));
    }

    #[test]
    fn an_organizer_also_presents() {
        let organizer = role_names(Some(MeetingRole::Organizer));
        assert_eq!(organizer, serde_json::json!(["Organizer", "Presenter"]));
        assert_eq!(role_names(None), serde_json::json!(["Guest"]));
    }
}

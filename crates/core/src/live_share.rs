//! Keeps the page of an app the same for everybody in a meeting.

use chatsvc::live_share::{LiveSharePlace, LiveShareRequest};
use serde_json::Value;

use crate::engine::{SyncEngine, error_status};
use crate::error::{Error, Result};
use crate::remote::Remote;

const PERMISSION: &str = "LiveShareSession.ReadWrite.Chat";
const NO_TOKEN: &str = "30103";
const OTHER: &str = "30115";

impl<R: Remote> SyncEngine<R> {
    /// Whether the chat gave the app the permission.
    pub async fn app_may_live_share(&self, chat_id: &str, app_id: &str) -> bool {
        let allowed = self.remote.app_has_permission(chat_id, app_id, PERMISSION);
        allowed.await.unwrap_or_else(|error| {
            log::warn!("the permission for Live Share: {error}");
            false
        })
    }

    /// An error is the number that Teams tells the page.
    pub async fn live_share(
        &self,
        place: &LiveSharePlace,
        request: &LiveShareRequest,
    ) -> std::result::Result<Value, String> {
        let answer: Result<Value> = self.remote.live_share(place, request).await;
        answer.map_err(|error| {
            log::warn!("Live Share: {error}");
            error_code(&error)
        })
    }
}

fn error_code(error: &Error) -> String {
    let signed_out = matches!(
        error,
        Error::Graph(graph::Error::Session(
            session::Error::NoFreshToken { .. } | session::Error::LoginRequired(_)
        ))
    );
    if signed_out {
        return NO_TOKEN.into();
    }
    let status = error_status(error).unwrap_or_default();
    let code = match status {
        400 => "30105",
        401 => "30106",
        403 => "30107",
        404 => "30108",
        405..500 => "30109",
        500 => "30110",
        501 => "30111",
        502 => "30112",
        503 => "30113",
        504.. => "30114",
        _ => OTHER,
    };
    if (400..500).contains(&status) {
        code.into()
    } else {
        format!("30104. Inner error code: {code}")
    }
}

#[cfg(test)]
mod tests {
    use super::error_code;
    use crate::error::Error;

    fn answered(status: u16) -> Error {
        let error = session::Error::api(status, "", serde_json::Value::Null);
        Error::Graph(graph::Error::Session(error))
    }

    #[test]
    fn a_page_gets_the_numbers_of_teams() {
        assert_eq!(error_code(&answered(403)), "30107");
        assert_eq!(error_code(&answered(429)), "30109");
        assert_eq!(error_code(&answered(503)), "30104. Inner error code: 30113");
        let no_token = session::Error::LoginRequired("x".into());
        let no_token = Error::Graph(graph::Error::Session(no_token));
        assert_eq!(error_code(&no_token), "30103");
    }
}

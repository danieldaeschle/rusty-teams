use serde_json::{Value, json};
use session::{Method, Scope};

use crate::client::Graph;
use crate::error::Result;
use crate::models::Member;
use crate::urls;

const TABS_SCOPE: &str = "TeamsTab.ReadWrite.All";
const MEMBERS_SCOPE: &str = "ChannelMember.Read.All";

fn web_url(tab: &Value) -> Option<String> {
    tab.get("webUrl")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

/// <https://learn.microsoft.com/graph/api/channel-post-tabs>
fn new_tab_body(name: &str, app_id: &str, entity_id: Option<&str>, url: &str) -> Value {
    json!({
        "displayName": name,
        "teamsApp@odata.bind": urls::catalog_app(app_id),
        "configuration": {
            "entityId": entity_id,
            "contentUrl": url,
            "websiteUrl": entity_id.is_none().then_some(url),
            "removeUrl": null,
        },
    })
}

impl Graph {
    /// Gives back the ID of the new tab.
    pub async fn add_channel_tab(
        &self,
        team_id: &str,
        channel_id: &str,
        name: &str,
        app_id: &str,
        entity_id: Option<&str>,
        url: &str,
    ) -> Result<Option<String>> {
        let answer = self
            .session()
            .request(
                Method::Post,
                &urls::channel_tabs(team_id, channel_id),
                &Scope::graph(TABS_SCOPE),
                Some(new_tab_body(name, app_id, entity_id, url)),
            )
            .await?;
        Ok(answer.body["id"].as_str().map(str::to_owned))
    }

    /// <https://learn.microsoft.com/graph/api/channel-patch-tabs>
    pub async fn rename_channel_tab(
        &self,
        team_id: &str,
        channel_id: &str,
        tab_id: &str,
        name: &str,
    ) -> Result<()> {
        let url = urls::channel_tab(team_id, channel_id, tab_id);
        let body = json!({"displayName": name});
        self.write(Method::Patch, &url, TABS_SCOPE, Some(body))
            .await
    }

    /// <https://learn.microsoft.com/graph/api/channel-delete-tabs>
    pub async fn remove_channel_tab(
        &self,
        team_id: &str,
        channel_id: &str,
        tab_id: &str,
    ) -> Result<()> {
        let url = urls::channel_tab(team_id, channel_id, tab_id);
        self.write(Method::Delete, &url, TABS_SCOPE, None).await
    }

    pub async fn channel_tab_web_url(
        &self,
        team_id: &str,
        channel_id: &str,
        tab_id: &str,
    ) -> Result<Option<String>> {
        let tab = self
            .get(
                &urls::channel_tab(team_id, channel_id, tab_id),
                &Scope::graph(TABS_SCOPE),
            )
            .await?;
        Ok(web_url(&tab))
    }

    pub async fn channel_member_count(&self, team_id: &str, channel_id: &str) -> Result<usize> {
        let members: Vec<Value> = self
            .get_all(
                &urls::channel_members(team_id, channel_id),
                Scope::graph(MEMBERS_SCOPE),
            )
            .await?;
        Ok(members.len())
    }

    pub async fn channel_member_list(
        &self,
        team_id: &str,
        channel_id: &str,
    ) -> Result<Vec<Member>> {
        self.get_all(
            &urls::channel_member_list(team_id, channel_id),
            Scope::graph(MEMBERS_SCOPE),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_tab_deep_link_is_its_web_url() {
        let tab = json!({"id": "t1", "displayName": "Plan", "webUrl": "https://teams.microsoft.com/l/channel/19%3Ac/tab%3A%3At1?groupId=g&tenantId=t"});
        assert_eq!(
            web_url(&tab).as_deref(),
            Some("https://teams.microsoft.com/l/channel/19%3Ac/tab%3A%3At1?groupId=g&tenantId=t")
        );
    }

    #[test]
    fn a_tab_without_a_usable_web_url_has_none() {
        assert_eq!(web_url(&json!({"id": "t1"})), None);
        assert_eq!(web_url(&json!({"webUrl": "javascript:alert(1)"})), None);
    }

    #[test]
    fn a_new_tab_shows_a_website_or_a_file() {
        let page = "https://example.com/plan";
        assert_eq!(
            new_tab_body("Plan", "com.microsoft.teamspace.tab.web", None, page),
            json!({
                "displayName": "Plan",
                "teamsApp@odata.bind": "https://graph.microsoft.com/v1.0/appCatalogs/teamsApps/com.microsoft.teamspace.tab.web",
                "configuration": {
                    "entityId": null,
                    "contentUrl": page,
                    "websiteUrl": page,
                    "removeUrl": null,
                },
            })
        );
        let file = new_tab_body("Plan", "word", Some("f1"), page);
        assert_eq!(file["configuration"]["entityId"], "f1");
        assert_eq!(file["configuration"]["websiteUrl"], Value::Null);
    }

    #[test]
    fn the_tab_url_names_team_channel_and_tab() {
        assert_eq!(
            urls::channel_tab("team", "19:c@thread.tacv2", "tab-1"),
            "https://graph.microsoft.com/v1.0/teams/team/channels/19%3Ac%40thread.tacv2/tabs/tab-1"
        );
    }
}

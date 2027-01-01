//! Which apps the user opened last. Teams keeps one list for the app bar and the meetings.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use session::{Method, Request};

use crate::app_bar::AppBarClient;
use crate::cards::{CardTransport, spaces_scope};
use crate::error::{Error, Result};

/// The lists of the answer, and how much of each Teams sends back.
const LISTS: [(&str, usize); 6] = [
    ("apps", 300),
    ("appActions", 75),
    ("appScenes", 75),
    ("appsMru", 150),
    ("appsMfu", 20),
    ("appCommands", 75),
];

/// A whole answer, because saving it writes every list again.
#[derive(Debug, Clone, PartialEq)]
pub struct AppUsage(Map<String, Value>);

impl AppUsage {
    fn parse(mut body: Value) -> Result<Self> {
        let mut found = match body.get_mut("value").map(Value::take) {
            Some(Value::Object(found)) => found,
            // Somebody who has not used an app yet.
            Some(Value::Null) => Map::new(),
            _ => return Err(Error::UnexpectedAnswer("no app usage".into())),
        };
        found.retain(|key, _| LISTS.iter().any(|(name, _)| name == key));
        // What is not understood here would be saved as an empty list.
        let readable = found.values().all(|list| list.is_array() || list.is_null());
        if !readable || (!found.is_empty() && !found.contains_key("appsMru")) {
            return Err(Error::UnexpectedAnswer("unknown app usage".into()));
        }
        found.retain(|_, list| list.is_array());
        Ok(Self(found))
    }

    fn list(&mut self, name: &str) -> &mut Vec<Value> {
        let list = self.0.entry(name).or_insert_with(|| json!([]));
        list.as_array_mut().expect("only arrays are kept")
    }

    /// The ids of the apps, the last used one first.
    pub fn last_used(&self) -> Vec<String> {
        let mut used: Vec<(Option<DateTime<Utc>>, &str)> =
            (self.0.get("appsMru").and_then(Value::as_array))
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let at = entry["lastUsedTimeStamp"].as_str();
                    Some((at.and_then(|at| at.parse().ok()), entry["appId"].as_str()?))
                })
                .collect();
        used.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        used.into_iter().map(|(_, id)| id.to_owned()).collect()
    }

    fn used(&mut self, app_id: &str, now: DateTime<Utc>) {
        let is_it = |id: &Value| {
            id.as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(app_id))
        };
        let apps = self.list("apps");
        apps.retain(|id| !is_it(id));
        apps.insert(0, json!(app_id));
        let last_used = self.list("appsMru");
        last_used.retain(|entry| !is_it(&entry["appId"]));
        let at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
        last_used.insert(0, json!({"appId": app_id, "lastUsedTimeStamp": at}));
        for (name, most) in LISTS {
            self.list(name).truncate(most);
        }
        if self.list("appsMfu").is_empty() {
            self.0.remove("appsMfu");
        }
    }
}

impl<T: CardTransport> AppBarClient<T> {
    pub async fn app_usage(&self) -> Result<AppUsage> {
        let request = Request::get(self.usage_url());
        AppUsage::parse(self.usage_answer(request).await?)
    }

    /// Notes that the user opened the app now, so that Teams lists it first too.
    pub async fn note_app_use(&self, app_id: &str, now: DateTime<Utc>) -> Result<AppUsage> {
        let mut usage = self.app_usage().await?;
        usage.used(app_id, now);
        let body = Value::Object(usage.0.clone());
        let request = Request::with_body(Method::Post, self.usage_url(), body);
        self.usage_answer(request).await?;
        Ok(usage)
    }

    async fn usage_answer(&self, request: Request) -> Result<Value> {
        let answer = self.transport.send(request, spaces_scope()).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "app usage",
                answer.body,
            )));
        }
        Ok(answer.body)
    }

    fn usage_url(&self) -> String {
        format!("{}/users/apps/usage", self.mt_base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_used_app_comes_first_and_the_rest_stays() {
        let body = json!({"value": {
            "apps": ["a", "B"],
            "appActions": [{"appId": "a", "actionId": "x"}],
            "appScenes": null,
            "appsMru": [
                {"appId": "a", "lastUsedTimeStamp": "2026-12-01T08:00:00.000Z"},
                {"appId": "B", "lastUsedTimeStamp": "2026-12-02T08:00:00.1234567Z"},
                {"appId": "never"},
            ],
            "appsMfu": [{"date": "20270101", "appsDailyUsageMap": [{"appId": "b", "count": 2}]}],
            "other": 1,
        }});
        let mut usage = AppUsage::parse(body).unwrap();
        assert_eq!(usage.last_used(), ["B", "a", "never"]);

        let now = "2027-01-01T10:00:00Z".parse().unwrap();
        usage.used("b", now);
        usage.used("new", now + chrono::TimeDelta::seconds(1));
        assert_eq!(usage.last_used(), ["new", "b", "a", "never"]);
        let sent = Value::Object(usage.0);
        assert_eq!(sent["apps"], json!(["new", "b", "a"]));
        assert_eq!(sent["appActions"], json!([{"appId": "a", "actionId": "x"}]));
        assert_eq!(sent["appsMfu"][0]["appsDailyUsageMap"][0]["count"], 2);
        assert_eq!(sent["appScenes"], json!([]));
        assert!(sent.get("other").is_none());

        let mut nobody = AppUsage::parse(json!({"value": null})).unwrap();
        nobody.used("a", now);
        assert_eq!(nobody.last_used(), ["a"]);
        assert!(!nobody.0.contains_key("appsMfu"));
        for unknown in [
            json!({"error": "busy"}),
            json!({"value": {"apps": ["a"]}}),
            json!({"value": {"appsMru": {"a": "2026-12-01"}}}),
        ] {
            assert!(AppUsage::parse(unknown.clone()).is_err(), "{unknown}");
        }
    }
}

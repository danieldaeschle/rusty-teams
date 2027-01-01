//! The email address of a channel: what is sent to it appears as a post.

use serde_json::{Value, json};
use session::{Method, Request};

use crate::error::Result;
use crate::language_settings::with_headers;
use crate::messages::{encode, ensure_success};
use crate::pins::CsaTransport;
use crate::team_admin::{TeamAdmin, refusal};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelEmailSenders {
    Anyone,
    Members,
    Domains,
}

impl ChannelEmailSenders {
    fn name(self) -> &'static str {
        match self {
            ChannelEmailSenders::Anyone => "anyone",
            ChannelEmailSenders::Members => "members",
            ChannelEmailSenders::Domains => "domains",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelEmail {
    pub address: String,
    pub senders: ChannelEmailSenders,
    pub domains: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelEmailProblem {
    /// Teams still sets up the team.
    NotReady,
    Forbidden,
    /// There is no address yet, and a student cannot make one.
    AskEducator,
    Unknown,
}

pub type ChannelEmailAnswer = std::result::Result<ChannelEmail, ChannelEmailProblem>;

fn parse(answer: &Value) -> ChannelEmailAnswer {
    match answer["errorCode"].as_str().unwrap_or_default() {
        "" => {}
        "ProvisionEmailAddressFailed" => return Err(ChannelEmailProblem::NotReady),
        "EmailUserIsNotAdmin" | "EmailUserIsNotInTeam" => {
            return Err(ChannelEmailProblem::Forbidden);
        }
        _ => return Err(ChannelEmailProblem::Unknown),
    }
    let address = answer["emailAddressDetails"]["emailId"].as_str();
    let address = address.filter(|address| !address.is_empty());
    let allowed = &answer["allowedSenders"];
    let domains = allowed["allowedDomains"].as_array();
    Ok(ChannelEmail {
        address: address.ok_or(ChannelEmailProblem::Unknown)?.to_owned(),
        senders: match allowed["allowedSenderType"].as_str() {
            Some("anyone") => ChannelEmailSenders::Anyone,
            Some("domains") => ChannelEmailSenders::Domains,
            _ => ChannelEmailSenders::Members,
        },
        domains: domains
            .into_iter()
            .flatten()
            .filter_map(|domain| domain.as_str().map(str::to_owned))
            .collect(),
    })
}

fn senders_body(senders: ChannelEmailSenders, domains: &[String]) -> Value {
    let domains =
        (senders == ChannelEmailSenders::Domains && !domains.is_empty()).then_some(domains);
    json!({"allowedSenderType": senders.name(), "allowedDomains": domains})
}

impl<T: CsaTransport> TeamAdmin<T> {
    /// A channel without an address gets one, as in Teams: only its members can write to it.
    pub async fn channel_email(
        &self,
        channel_id: &str,
        may_create: bool,
    ) -> Result<ChannelEmailAnswer> {
        let url = self.channel_email_url(channel_id);
        let mut answer = self
            .middle_tier
            .send(with_headers(Request::get(url.clone())))
            .await?;
        if answer.body["errorCode"] == "NotFound" {
            if !may_create {
                return Ok(Err(ChannelEmailProblem::AskEducator));
            }
            let body = senders_body(ChannelEmailSenders::Members, &[]);
            let request = Request::with_body(Method::Post, url, body);
            answer = self.middle_tier.send(with_headers(request)).await?;
        }
        if answer.body["errorCode"].as_str().is_none_or(str::is_empty) {
            ensure_success(&answer)?;
        }
        Ok(parse(&answer.body))
    }

    pub async fn set_channel_email_senders(
        &self,
        channel_id: &str,
        senders: ChannelEmailSenders,
        domains: &[String],
    ) -> Result<()> {
        let request = Request::with_body(
            Method::Put,
            self.channel_email_url(channel_id),
            senders_body(senders, domains),
        );
        let answer = self.middle_tier.send(with_headers(request)).await?;
        refusal(&answer.body, "channel email senders")?;
        ensure_success(&answer)
    }

    pub async fn remove_channel_email(&self, channel_id: &str) -> Result<()> {
        let mut request = Request::get(self.channel_email_url(channel_id));
        request.method = Method::Delete;
        let answer = self.middle_tier.send(with_headers(request)).await?;
        refusal(&answer.body, "remove channel email")?;
        ensure_success(&answer)
    }

    fn channel_email_url(&self, channel_id: &str) -> String {
        format!("{}/email", self.channels_url(&encode(channel_id)))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{ChannelEmail, ChannelEmailProblem, ChannelEmailSenders, parse};

    #[test]
    fn an_answer_tells_the_address_or_why_there_is_none() {
        let answer = json!({
            "allowedSenders": {"allowedSenderType": "domains", "allowedDomains": ["contoso.com"]},
            "emailAddressDetails": {"emailId": "abc@emea.teams.ms"},
        });
        let expected = ChannelEmail {
            address: "abc@emea.teams.ms".into(),
            senders: ChannelEmailSenders::Domains,
            domains: vec!["contoso.com".into()],
        };
        assert_eq!(parse(&answer), Ok(expected));
        for (code, problem) in [
            ("ProvisionEmailAddressFailed", ChannelEmailProblem::NotReady),
            ("EmailUserIsNotAdmin", ChannelEmailProblem::Forbidden),
            ("EmailUserIsNotInTeam", ChannelEmailProblem::Forbidden),
            ("Other", ChannelEmailProblem::Unknown),
        ] {
            assert_eq!(parse(&json!({"errorCode": code})), Err(problem));
        }
        assert_eq!(parse(&json!({})), Err(ChannelEmailProblem::Unknown));
    }
}

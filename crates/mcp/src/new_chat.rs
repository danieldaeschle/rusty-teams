use rmcp::schemars;
use serde::Deserialize;

use crate::meetings::valid_email;

/// Teams rejects longer group names (same limit as renaming a group).
const MAX_TOPIC_CHARACTERS: usize = 250;
const MAX_PEOPLE: usize = 20;
const MAX_TEXT_CHARACTERS: usize = 20_000;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DraftNewChatParams {
    /// Email addresses of the people to chat with, 1 to 20, without the user's own. People of
    /// other organizations are found as External, like in the New chat search.
    pub emails: Vec<String>,
    /// Group name, optional. Only for two or more people.
    pub topic: Option<String>,
    /// First message. Markdown is allowed.
    pub text: String,
    /// Your session id.
    pub session_id: Option<String>,
    /// Your name.
    pub agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedDraft {
    pub emails: Vec<String>,
    pub topic: Option<String>,
    pub text: String,
}

/// Validates and normalises the request before any lookup: trimmed, lowercased, de-duplicated
/// addresses, a group name only for groups.
pub fn check_draft(params: &DraftNewChatParams) -> Result<CheckedDraft, String> {
    let mut emails: Vec<String> = Vec::new();
    for raw in &params.emails {
        let email = raw.trim().to_lowercase();
        if !valid_email(&email) {
            return Err(format!("{raw:?} is not an email address"));
        }
        if !emails.contains(&email) {
            emails.push(email);
        }
    }
    if emails.is_empty() || emails.len() > MAX_PEOPLE {
        return Err(format!("emails must hold 1 to {MAX_PEOPLE} addresses"));
    }
    let topic = params
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|topic| !topic.is_empty())
        .map(str::to_owned);
    if let Some(topic) = &topic {
        if emails.len() < 2 {
            return Err("a group name needs at least two people".to_owned());
        }
        if topic.chars().count() > MAX_TOPIC_CHARACTERS {
            return Err(format!(
                "topic must be at most {MAX_TOPIC_CHARACTERS} characters"
            ));
        }
    }
    let text = params.text.trim();
    if text.is_empty() || text.chars().count() > MAX_TEXT_CHARACTERS {
        return Err(format!(
            "text must be 1 to {MAX_TEXT_CHARACTERS} characters long"
        ));
    }
    Ok(CheckedDraft {
        emails,
        topic,
        text: text.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(emails: &[&str], topic: Option<&str>, text: &str) -> DraftNewChatParams {
        DraftNewChatParams {
            emails: emails.iter().map(|email| (*email).to_owned()).collect(),
            topic: topic.map(str::to_owned),
            text: text.to_owned(),
            session_id: None,
            agent: None,
        }
    }

    #[test]
    fn addresses_are_trimmed_lowercased_and_deduplicated() {
        let checked = check_draft(&params(
            &[" Ann@Contoso.com", "ann@contoso.com", "bo@fabrikam.com"],
            Some("  Planning "),
            " hello ",
        ))
        .unwrap();
        assert_eq!(checked.emails, ["ann@contoso.com", "bo@fabrikam.com"]);
        assert_eq!(checked.topic.as_deref(), Some("Planning"));
        assert_eq!(checked.text, "hello");
    }

    #[test]
    fn a_group_name_needs_a_group() {
        assert!(check_draft(&params(&["ann@contoso.com"], Some("Planning"), "hi")).is_err());
        assert!(check_draft(&params(&["ann@contoso.com"], Some("  "), "hi")).is_ok());
    }

    #[test]
    fn bad_input_is_refused() {
        assert!(check_draft(&params(&[], None, "hi")).is_err());
        assert!(check_draft(&params(&["not-an-address"], None, "hi")).is_err());
        assert!(check_draft(&params(&["ann@contoso.com"], None, "   ")).is_err());
        let long = "x".repeat(MAX_TOPIC_CHARACTERS + 1);
        assert!(
            check_draft(&params(
                &["ann@contoso.com", "bo@fabrikam.com"],
                Some(&long),
                "hi"
            ))
            .is_err()
        );
    }
}

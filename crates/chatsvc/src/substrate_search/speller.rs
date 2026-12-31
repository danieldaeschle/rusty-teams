//! "Did you mean": the spelling that the answer of a query suggests.

use serde_json::Value;

/// Where Teams web reads it (`data-resolvers-search`).
const TYPE: &str = "/QueryAlterationResponse/QueryAlterationType";
const ALTERED_QUERY: &str = "/QueryAlterationResponse/QueryAlteration/AlteredQuery/RawString";

/// The words to search for instead of `text`. The query of messages and files also has the
/// conditions of the filters. They are taken off if the server sends them back.
pub(super) fn suggested_text(text: &str, body: &Value, answer: &Value) -> Option<String> {
    let field = |path| answer.pointer(path).and_then(Value::as_str);
    if field(TYPE)? != "Suggestion" {
        return None;
    }
    let text = text.trim();
    let altered = field(ALTERED_QUERY)?.trim();
    let queries = body["EntityRequests"].as_array().into_iter().flatten();
    let words = queries
        .filter_map(|entity| {
            let query = entity["query"]["queryString"].as_str()?;
            // The words come last for messages and first for files.
            match query.strip_suffix(text) {
                Some(conditions) => altered.strip_prefix(conditions),
                None => altered.strip_suffix(query.strip_prefix(text)?),
            }
        })
        .chain([altered])
        .min_by_key(|words| words.len())?
        .trim();
    // Every condition has a colon. One that is left means that the server rewrote it too.
    let colons = |text: &str| text.matches(':').count();
    let is_new = !words.is_empty() && words.to_lowercase() != text.to_lowercase();
    (!text.is_empty() && is_new && colons(words) <= colons(text)).then(|| words.to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::request::query_body;
    use super::super::{FileFilter, FileKind, MessageFilter, QueryRequest, QueryScope};
    use super::*;

    fn answer(kind: &str, altered: &str) -> Value {
        json!({"QueryAlterationResponse": {
            "QueryAlterationType": kind,
            "QueryAlteration": {"AlteredQuery": {"RawString": altered}},
        }})
    }

    fn suggested(request: &QueryRequest, answer: &Value) -> Option<String> {
        let body = query_body(request, "user", "session", "search");
        suggested_text(&request.text, &body, answer)
    }

    #[test]
    fn the_suggested_words_come_without_conditions() {
        let messages = QueryRequest::new("relase plan", QueryScope::Messages)
            .with_filters(vec![MessageFilter::HasAttachment]);
        let files = QueryRequest::new("relase plan", QueryScope::Files)
            .with_file_filters(vec![FileFilter::Kind(FileKind::Pdf)]);
        let all = QueryRequest::new("relase plan", QueryScope::All);
        for (request, altered) in [
            (
                &messages,
                "NOT (isClientSoftDeleted:TRUE) AND hasattachment:yes AND release plan",
            ),
            (
                &files,
                "release plan AND (filetype:pdf OR fileExtension:pdf)",
            ),
            (&messages, "release plan"),
            (&files, "release plan"),
            (&all, "release plan"),
            (&all, "NOT (isClientSoftDeleted:TRUE) AND release plan"),
        ] {
            let found = suggested(request, &answer("Suggestion", altered));
            assert_eq!(found.as_deref(), Some("release plan"), "{altered}");
        }
    }

    #[test]
    fn only_another_spelling_is_a_suggestion() {
        let all = QueryRequest::new("Release", QueryScope::All);
        for answer in [
            json!({}),
            json!({"QueryAlterationResponse": null}),
            json!({"QueryAlterationResponse": {"QueryAlterationType": "Suggestion"}}),
            answer("Suggestion", ""),
            answer("Suggestion", "release"),
            answer("Modification", "releases"),
            answer("Suggestion", "not (isclientsoftdeleted:true) and releases"),
        ] {
            assert_eq!(suggested(&all, &answer), None, "{answer}");
        }
        let person_only = QueryRequest::new("", QueryScope::Messages);
        let altered = answer("Suggestion", "NOT (isClientSoftDeleted:TRUE)");
        assert_eq!(suggested(&person_only, &altered), None);
    }
}

//! Compares a body with what Teams web sends. The tests of `calling` use this file too.

use serde_json::{Value, json};

/// `expected` is an entry of a fixture: `body`, and `differs` for what we send on purpose although
/// Teams does not.
pub fn check_body(name: &str, expected: &Value, sent: &Value) {
    let mut wrong = Vec::new();
    compare("", &expected["body"], sent, &mut wrong);
    if let Some(differs) = expected["differs"].as_object() {
        wrong.retain(|line| {
            !differs
                .keys()
                .any(|field| *line == format!("{field} is not sent by Teams"))
        });
    }
    assert!(wrong.is_empty(), "{name}: {wrong:#?}");
}

/// Adds what is wrong in `sent` to `wrong`, with the path of the field.
fn compare(path: &str, expected: &Value, sent: &Value, wrong: &mut Vec<String>) {
    let fits = match (expected, sent) {
        (Value::Object(fields), Value::Object(sent)) => {
            let at = |key: &str| format!("{path}.{key}").trim_matches('.').to_owned();
            for (key, value) in fields {
                let name = key.trim_end_matches('?');
                match sent.get(name) {
                    Some(sent) => compare(&at(name), value, sent, wrong),
                    None if key.ends_with('?') => {}
                    None => wrong.push(format!("{} is missing", at(name))),
                }
            }
            let known =
                |key: &String| fields.contains_key(key) || fields.contains_key(&format!("{key}?"));
            let extra = sent.keys().filter(|key| !known(key));
            wrong.extend(extra.map(|key| format!("{} is not sent by Teams", at(key))));
            true
        }
        (Value::Array(items), Value::Array(sent)) => {
            for item in sent {
                compare(&format!("{path}[]"), &items[0], item, wrong);
            }
            !sent.is_empty()
        }
        (Value::String(kind), sent) if kind.starts_with('<') => match kind.as_str() {
            "<string>" => sent.is_string(),
            "<number>" => sent.is_number(),
            "<boolean>" => sent.is_boolean(),
            "<array>" => sent.is_array(),
            "<object>" => sent.is_object(),
            "<null>" => sent.is_null(),
            other => panic!("unknown kind {other} in the fixture"),
        },
        (expected, sent) => expected == sent,
    };
    if !fits {
        wrong.push(format!("{path}: expected {expected}, sent {sent}"));
    }
}

#[test]
fn a_changed_request_is_noticed() {
    let expected = json!({"id": "<string>", "text?": "<string>", "kind": "a"});
    let wrong = |sent: Value| {
        let mut wrong = Vec::new();
        compare("", &expected, &sent, &mut wrong);
        wrong
    };
    assert!(wrong(json!({"id": "1", "kind": "a"})).is_empty());
    assert_eq!(wrong(json!({"kind": "a"})), ["id is missing"]);
    assert_eq!(
        wrong(json!({"id": "1", "kind": "a", "client": "rusty"})),
        ["client is not sent by Teams"]
    );
    assert_eq!(wrong(json!({"id": 1, "kind": "b"})).len(), 2);
}

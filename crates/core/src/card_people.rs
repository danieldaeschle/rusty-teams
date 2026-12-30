//! People in a card: `Component` with the name `graph.microsoft.com/user` or `.../users`.

use serde_json::Value;

use crate::adaptive_card::string_field;

const PERSON: &str = "graph.microsoft.com/user";
const PEOPLE: &str = "graph.microsoft.com/users";
const WORK_ACCOUNT_PREFIX: &str = "8:orgid:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardPeople {
    pub people: Vec<CardPerson>,
    pub show_picture: bool,
    pub show_name: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardPerson {
    pub user_id: Option<String>,
    pub name: String,
}

pub(crate) fn parse_people(value: &Value) -> Option<CardPeople> {
    let properties = value.get("properties")?;
    let (people, single) = match string_field(value, "name")? {
        PERSON => (vec![parse_person(properties)?], true),
        PEOPLE => {
            let users = properties.get("users")?.as_array()?;
            (users.iter().filter_map(parse_person).collect(), false)
        }
        _ => return None,
    };
    let style = string_field(properties, "style").unwrap_or_default();
    (!people.is_empty()).then(|| CardPeople {
        people,
        show_picture: !style.eq_ignore_ascii_case("nameOnly"),
        show_name: match style.to_ascii_lowercase().as_str() {
            "icononly" => false,
            "nameonly" | "iconandname" => true,
            _ => single,
        },
    })
}

fn parse_person(value: &Value) -> Option<CardPerson> {
    let text = |name: &str| {
        string_field(value, name)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let user_id = text("id").and_then(|id| {
        if id.contains(':') {
            return Some(id.to_owned());
        }
        let is_guid = id.len() == 36
            && id
                .chars()
                .all(|letter| letter.is_ascii_hexdigit() || letter == '-');
        is_guid.then(|| format!("{WORK_ACCOUNT_PREFIX}{}", id.to_ascii_lowercase()))
    });
    let name = text("displayName").or_else(|| text("userPrincipalName"))?;
    Some(CardPerson {
        user_id,
        name: name.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn one_person_has_a_name_and_a_set_shows_pictures() {
        let person = json!({"type": "Component", "name": PERSON, "properties": {
            "id": "00000000-0000-0000-0000-00000000000A", "displayName": "Mara Lindqvist"
        }});
        let shown = parse_people(&person).unwrap();
        assert!(shown.show_name && shown.show_picture);
        assert_eq!(
            shown.people[0].user_id.as_deref(),
            Some("8:orgid:00000000-0000-0000-0000-00000000000a")
        );

        let set = json!({"type": "Component", "name": PEOPLE, "properties": {"users": [
            {"id": "8:orgid:x", "displayName": "Mara Lindqvist"},
            {"id": "someone", "userPrincipalName": "dana@example.com"},
            {"id": "nobody"}
        ]}});
        let shown = parse_people(&set).unwrap();
        assert!(!shown.show_name);
        assert_eq!(shown.people.len(), 2);
        assert_eq!(shown.people[1].user_id, None);
        assert_eq!(shown.people[1].name, "dana@example.com");

        let event = json!({"name": "graph.microsoft.com/event", "properties": {}});
        assert_eq!(parse_people(&event), None);
    }
}

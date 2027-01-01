//! The people who may run a meeting beside its organizer.
use serde_json::{Value, json};

use crate::meeting_options::OptionWrite;

pub(crate) const CO_ORGANIZERS: &str = "CoOrganizers";
pub(crate) const SPECIFIED_PRESENTERS: &str = "SpecifiedPresenters";
pub(crate) const PEOPLE: &str = "PeopleSelection";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptionPerson {
    pub mri: String,
    pub object_id: Option<String>,
    pub upn: Option<String>,
    /// The service does not send it.
    pub name: Option<String>,
}

impl OptionPerson {
    pub(crate) fn from_answer(person: &Value) -> Option<OptionPerson> {
        let text = |name: &str| {
            let text = person[name].as_str().filter(|text| !text.is_empty());
            text.map(str::to_owned)
        };
        Some(OptionPerson {
            mri: text("mri")?,
            object_id: text("objectId"),
            upn: text("upn"),
            name: None,
        })
    }

    pub fn title(&self) -> &str {
        let name = self.name.as_deref().or(self.upn.as_deref());
        name.unwrap_or(&self.mri)
    }

    /// Teams does not offer people it does not know, such as somebody without an account.
    pub(crate) fn is_known(&self) -> bool {
        self.object_id.is_some() && self.upn.is_some()
    }

    pub(crate) fn body(&self) -> Value {
        json!({"upn": self.upn, "mri": self.mri, "objectId": self.object_id})
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoOrganizers {
    pub chosen: Vec<OptionPerson>,
    /// Everybody who can be chosen, the chosen ones included.
    pub people: Vec<OptionPerson>,
    pub(crate) limit: Option<usize>,
}

pub(crate) fn people_in(list: &Value) -> impl Iterator<Item = OptionPerson> + '_ {
    let list = list.as_array().into_iter().flatten();
    list.filter_map(OptionPerson::from_answer)
}

impl CoOrganizers {
    /// `None` when Teams does not let the user choose them in this meeting.
    pub(crate) fn from_response(body: &Value) -> Option<CoOrganizers> {
        let options = body["options"].as_array()?;
        let named = |name: &str| options.iter().find(|option| option["name"] == name);
        let option = named(CO_ORGANIZERS)
            .filter(|option| option["isDisabled"] != true && option["isLocked"] != true)?;
        let chosen: Vec<_> = people_in(&option["selectedPeople"]).collect();
        let organizer = body["organizer"]["mri"].as_str();
        let presenters: Vec<_> = named(SPECIFIED_PRESENTERS)
            .map(|option| people_in(&option["selectedPeople"]).collect())
            .unwrap_or_default();
        let mut people = chosen.clone();
        let invitees = people_in(&body["invitees"]).chain(people_in(&option["invitees"]));
        for invitee in invitees.filter(OptionPerson::is_known) {
            let listed = |list: &[OptionPerson]| list.iter().any(|known| known.mri == invitee.mri);
            // Somebody with a role already is not offered a second one.
            if organizer != Some(&invitee.mri) && !listed(&people) && !listed(&presenters) {
                people.push(invitee);
            }
        }
        let limit = option["maxPeopleSelectionAllowed"].as_u64();
        Some(CoOrganizers {
            chosen,
            people,
            limit: limit.filter(|limit| *limit > 0).map(|limit| limit as usize),
        })
    }

    pub fn is_chosen(&self, mri: &str) -> bool {
        self.chosen.iter().any(|person| person.mri == mri)
    }

    /// Nobody else can be chosen.
    pub fn is_full(&self) -> bool {
        self.limit.is_some_and(|limit| self.chosen.len() >= limit)
    }

    pub fn toggle(&mut self, mri: &str) {
        if self.is_chosen(mri) {
            self.chosen.retain(|person| person.mri != mri);
        } else if !self.is_full() {
            let person = self.people.iter().find(|person| person.mri == mri);
            self.chosen.extend(person.cloned());
        }
    }

    pub fn object_ids(&self) -> Vec<String> {
        let people = self.people.iter();
        people
            .filter_map(|person| person.object_id.clone())
            .collect()
    }

    pub fn name_people(&mut self, name_of: impl Fn(&str) -> Option<String>) {
        for person in self.people.iter_mut().chain(&mut self.chosen) {
            person.name = person.object_id.as_deref().and_then(&name_of);
        }
        let title = |person: &OptionPerson| person.title().to_lowercase();
        self.people.sort_by_key(title);
        self.chosen.sort_by_key(title);
    }

    /// The write that turns the ones chosen before into these.
    pub(crate) fn write(&self, before: &CoOrganizers) -> Option<OptionWrite> {
        let same = self.chosen.len() == before.chosen.len()
            && self
                .chosen
                .iter()
                .all(|person| before.is_chosen(&person.mri));
        if same {
            return None;
        }
        let mut value = json!({
            "selectedPeople": self.chosen.iter().map(OptionPerson::body).collect::<Vec<_>>(),
        });
        if let Some(limit) = self.limit {
            value["maxPeopleSelectionAllowed"] = json!(limit);
        }
        Some(OptionWrite {
            name: CO_ORGANIZERS,
            kind: PEOPLE,
            value,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::CoOrganizers;

    fn person(name: &str) -> Value {
        json!({"mri": format!("8:orgid:{name}"), "objectId": name, "upn": format!("{name}@example.com")})
    }

    fn answer() -> Value {
        json!({
            "organizer": person("me"),
            "invitees": [
                person("me"), person("cy"), person("bo"), person("ada"), person("dee"),
                {"upn": "somebody@example.org"},
            ],
            "options": [
                {"name": "SpecifiedPresenters", "selectedPeople": [person("dee")]},
                {
                    "name": "CoOrganizers", "type": "PeopleSelection",
                    "selectedPeople": [person("bo")], "maxPeopleSelectionAllowed": 2,
                },
            ],
        })
    }

    fn names(list: &[super::OptionPerson]) -> Vec<&str> {
        list.iter().map(|person| person.title()).collect()
    }

    #[test]
    fn invited_people_without_a_role_can_be_chosen() {
        let mut found = CoOrganizers::from_response(&answer()).unwrap();
        found.name_people(|id| (id != "cy").then(|| id.to_uppercase()));
        assert_eq!(names(&found.people), ["ADA", "BO", "cy@example.com"]);
        assert_eq!(names(&found.chosen), ["BO"]);
        found.toggle("8:orgid:ada");
        assert!(found.is_full());
        found.toggle("8:orgid:cy");
        assert_eq!(names(&found.chosen), ["BO", "ADA"]);
    }

    #[test]
    fn a_locked_option_is_not_offered() {
        let mut locked = answer();
        locked["options"][1]["isLocked"] = json!(true);
        assert_eq!(CoOrganizers::from_response(&locked), None);
        assert_eq!(CoOrganizers::from_response(&json!({"options": []})), None);
    }

    #[test]
    fn somebody_chosen_without_an_address_stays_chosen() {
        let mut body = answer();
        let unknown = json!({"mri": "8:orgid:eve", "objectId": null, "upn": null});
        body["options"][1]["selectedPeople"] = json!([unknown]);
        let before = CoOrganizers::from_response(&body).unwrap();
        let mut after = before.clone();
        after.toggle("8:orgid:ada");
        let write = after.write(&before).unwrap();
        assert_eq!(
            write.value["selectedPeople"],
            json!([unknown, person("ada")])
        );
    }

    #[test]
    fn only_another_choice_is_written() {
        let before = CoOrganizers::from_response(&answer()).unwrap();
        let mut after = before.clone();
        after.toggle("8:orgid:ada");
        after.toggle("8:orgid:bo");
        after.toggle("8:orgid:bo");
        let write = after.write(&before).unwrap();
        assert_eq!(
            write.value,
            json!({
                "selectedPeople": [person("ada"), person("bo")],
                "maxPeopleSelectionAllowed": 2,
            })
        );
        after.toggle("8:orgid:ada");
        assert_eq!(after.write(&before), None);
    }
}

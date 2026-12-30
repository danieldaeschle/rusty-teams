//! The people who interpret a meeting, set in its options.
use serde_json::{Value, json};

use crate::co_organizers::{CoOrganizers, OptionPerson, SPECIFIED_PRESENTERS, people_in};
use crate::meeting_options::OptionWrite;

pub(crate) const INTERPRETATION: &str = "Interpretation";
/// Teams: `maxLanguageGroups` when the service names none.
const DEFAULT_LIMIT: usize = 16;

/// People who interpret between the same two languages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InterpreterGroup {
    pub people: Vec<OptionPerson>,
    /// Languages as tags: "de", "pt-br". Empty until one is picked.
    pub source: String,
    pub target: String,
}

impl InterpreterGroup {
    fn is_complete(&self) -> bool {
        let languages = [&self.source, &self.target];
        !self.people.is_empty()
            && languages.iter().all(|language| !language.is_empty())
            && self.source != self.target
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interpreters {
    pub on: bool,
    pub groups: Vec<InterpreterGroup>,
    /// Everybody who can interpret, the chosen ones included.
    pub people: Vec<OptionPerson>,
    pub languages: Vec<String>,
    limit: usize,
}

impl Interpreters {
    /// `None` when Teams does not let the user set them in this meeting.
    pub(crate) fn from_response(body: &Value) -> Option<Interpreters> {
        let options = body["options"].as_array()?;
        let named = |name: &str| options.iter().find(|option| option["name"] == name);
        let option = named(INTERPRETATION)
            .filter(|option| option["isDisabled"] != true && option["isLocked"] != true)?;
        let languages = option["languages"].as_array()?;
        let mut groups: Vec<InterpreterGroup> = Vec::new();
        for interpreter in option["interpreters"].as_array().into_iter().flatten() {
            let text = |name: &str| interpreter[name].as_str().unwrap_or_default().to_owned();
            let (source, target) = (text("source"), text("target"));
            let person = OptionPerson::from_answer(interpreter);
            let same =
                |group: &&mut InterpreterGroup| group.source == source && group.target == target;
            match groups.iter_mut().find(same) {
                Some(group) => group.people.extend(person),
                None => groups.push(InterpreterGroup {
                    people: person.into_iter().collect(),
                    source,
                    target,
                }),
            }
        }
        let mut people: Vec<OptionPerson> = Vec::new();
        let chosen = groups.iter().flat_map(|group| group.people.clone());
        let organizer = body["organizer"]["mri"].as_str();
        let presenters: Vec<_> = named(SPECIFIED_PRESENTERS)
            .map(|option| people_in(&option["selectedPeople"]).collect())
            .unwrap_or_default();
        let invitees = people_in(&body["invitees"])
            .filter(OptionPerson::is_known)
            .filter(|person| organizer != Some(&person.mri))
            .filter(|person| !listed(&presenters, &person.mri));
        for person in chosen.chain(invitees) {
            if !listed(&people, &person.mri) {
                people.push(person);
            }
        }
        let limit = option["maxLanguageGroups"].as_u64();
        Some(Interpreters {
            on: option["currentValue"].as_bool()?,
            groups,
            people,
            languages: (languages.iter())
                .filter_map(|language| language.as_str().map(str::to_owned))
                .collect(),
            limit: limit.map_or(DEFAULT_LIMIT, |limit| limit as usize),
        })
    }

    pub fn turn(&mut self, on: bool) {
        self.on = on;
        if on && self.groups.is_empty() {
            self.add_group();
        }
    }

    pub fn can_add_group(&self) -> bool {
        self.groups.len() < self.limit
    }

    pub fn add_group(&mut self) {
        if self.can_add_group() {
            self.groups.push(InterpreterGroup::default());
        }
    }

    /// An empty group takes the place of the last one, as in Teams.
    pub fn remove_group(&mut self, index: usize) {
        if index < self.groups.len() {
            self.groups.remove(index);
        }
        if self.groups.is_empty() {
            self.add_group();
        }
    }

    pub fn is_chosen(&self, mri: &str) -> bool {
        self.on && (self.groups.iter()).any(|group| listed(&group.people, mri))
    }

    pub(crate) fn has_one_of(&self, people: &[OptionPerson]) -> bool {
        people.iter().any(|person| self.is_chosen(&person.mri))
    }

    pub(crate) fn take_out(&mut self, people: &[OptionPerson]) {
        for group in &mut self.groups {
            group.people.retain(|person| !listed(people, &person.mri));
        }
    }

    /// The people for one group: nobody interprets in two, and co-organizers do not interpret.
    pub fn choice(&self, index: usize, co_organizers: Option<&CoOrganizers>) -> CoOrganizers {
        let chosen = (self.groups.get(index)).map_or_else(Vec::new, |group| group.people.clone());
        let free = |person: &&OptionPerson| {
            listed(&chosen, &person.mri)
                || !self.is_chosen(&person.mri)
                    && !co_organizers.is_some_and(|people| people.is_chosen(&person.mri))
        };
        CoOrganizers {
            people: self.people.iter().filter(free).cloned().collect(),
            chosen,
            limit: None,
        }
    }

    pub fn object_ids(&self) -> Vec<String> {
        let ids = self.people.iter().map(|person| person.object_id.clone());
        ids.flatten().collect()
    }

    pub fn name_people(&mut self, name_of: impl Fn(&str) -> Option<String>) {
        let chosen = self.groups.iter_mut().flat_map(|group| &mut group.people);
        for person in self.people.iter_mut().chain(chosen) {
            person.name = person.object_id.as_deref().and_then(&name_of);
        }
        (self.people).sort_by_key(|person| person.title().to_lowercase());
    }

    /// Whether the change can be saved: every group has people and two languages.
    pub(crate) fn is_ready(&self, before: &Interpreters) -> bool {
        self.wire() == before.wire()
            || !self.on
            || !self.groups.is_empty() && self.groups.iter().all(InterpreterGroup::is_complete)
    }

    fn wire(&self) -> Value {
        let mut interpreters = Vec::new();
        for group in self.groups.iter().filter(|_| self.on) {
            for person in &group.people {
                let mut interpreter = person.body();
                interpreter["source"] = json!(group.source);
                interpreter["target"] = json!(group.target);
                interpreters.push(interpreter);
            }
        }
        json!({"currentValue": self.on, "interpreters": interpreters})
    }

    /// The write that turns the ones before into these.
    pub(crate) fn write(&self, before: &Interpreters) -> Option<OptionWrite> {
        let value = self.wire();
        (value != before.wire()).then_some(OptionWrite {
            name: INTERPRETATION,
            kind: INTERPRETATION,
            value,
        })
    }
}

fn listed(people: &[OptionPerson], mri: &str) -> bool {
    people.iter().any(|person| person.mri == mri)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{InterpreterGroup, Interpreters};

    fn person(name: &str) -> Value {
        json!({"mri": format!("8:orgid:{name}"), "objectId": name, "upn": format!("{name}@example.com")})
    }

    fn interpreter(name: &str, source: &str, target: &str) -> Value {
        let mut person = person(name);
        person["source"] = json!(source);
        person["target"] = json!(target);
        person
    }

    fn answer(on: bool, interpreters: Value) -> Value {
        json!({
            "organizer": person("me"),
            "invitees": [person("me"), person("ada"), person("bo"), person("cy"), person("dee")],
            "options": [
                {"name": "SpecifiedPresenters", "selectedPeople": [person("dee")]},
                {
                    "name": "Interpretation", "type": "Interpretation", "currentValue": on,
                    "interpreters": interpreters, "languages": ["en", "de", "fr"],
                    "maxLanguageGroups": 2,
                },
            ],
        })
    }

    fn read(on: bool, interpreters: Value) -> Interpreters {
        Interpreters::from_response(&answer(on, interpreters)).unwrap()
    }

    fn names(people: &[super::OptionPerson]) -> Vec<&str> {
        let ids = people
            .iter()
            .filter_map(|person| person.object_id.as_deref());
        ids.collect()
    }

    #[test]
    fn interpreters_of_the_same_languages_are_one_group() {
        let both = json!([
            interpreter("ada", "en", "de"),
            interpreter("bo", "en", "de"),
            interpreter("cy", "en", "fr"),
        ]);
        let found = read(true, both);
        assert_eq!(names(&found.groups[0].people), ["ada", "bo"]);
        assert_eq!(names(&found.groups[1].people), ["cy"]);
        assert_eq!(names(&found.people), ["ada", "bo", "cy"]);
        assert!(!found.can_add_group());
        assert_eq!(names(&found.choice(1, None).people), ["cy"]);
    }

    #[test]
    fn a_group_needs_people_and_two_languages() {
        let before = read(false, json!([]));
        let mut after = before.clone();
        after.turn(true);
        assert_eq!(after.groups, [InterpreterGroup::default()]);
        assert!(!after.is_ready(&before));
        let mut people = after.choice(0, None);
        people.toggle("8:orgid:ada");
        after.groups[0].people = people.chosen;
        (after.groups[0].source, after.groups[0].target) = ("en".into(), "en".into());
        assert!(!after.is_ready(&before));
        after.groups[0].target = "de".into();
        assert!(after.is_ready(&before));
        assert_eq!(
            after.write(&before).unwrap().body(),
            json!({"options": [{
                "name": "Interpretation", "type": "Interpretation", "isRecommended": null,
                "currentValue": true, "interpreters": [interpreter("ada", "en", "de")],
            }]})
        );
        after.turn(false);
        assert_eq!(after.write(&before), None);
    }

    #[test]
    fn turning_it_off_takes_the_interpreters_out() {
        let before = read(true, json!([interpreter("ada", "en", "de")]));
        let mut after = before.clone();
        after.remove_group(0);
        assert!(!after.is_ready(&before));
        after.turn(false);
        assert!(after.is_ready(&before));
        let value = after.write(&before).unwrap().value;
        assert_eq!(value, json!({"currentValue": false, "interpreters": []}));
    }

    #[test]
    fn an_interpreter_who_becomes_a_co_organizer_gives_up_the_first_role() {
        let mut body = answer(true, json!([interpreter("ada", "en", "de")]));
        let option = |name: &str, value: &str| json!({"name": name, "currentValue": value});
        body["options"].as_array_mut().unwrap().extend([
            option("AutoAdmittedUsers", "Everyone"),
            option("PresenterOption", "Everyone"),
            option("AttendeeRestrictions", "UnRestricted"),
            option("AllowMeetingChat", "Enabled"),
            json!({"name": "AllowTeamsMeetingReactions", "currentValue": true}),
            option("AutoRecordAndTranscribeMode", "Off"),
            json!({"name": "CoOrganizers", "selectedPeople": []}),
        ]);
        let before = crate::MeetingOptions::from_response(&body).unwrap();
        let mut after = before.clone();
        after.interpreters.as_mut().unwrap().turn(false);
        let mut people = after.co_organizers.clone().unwrap();
        people.toggle("8:orgid:ada");
        after.choose_co_organizers(people);
        after.interpreters.as_mut().unwrap().turn(true);
        let names: Vec<_> = (before.changes(&after).iter())
            .map(|write| write.name)
            .collect();
        assert_eq!(names, ["Interpretation", "CoOrganizers"]);
        assert!(!after.interpreters.unwrap().is_chosen("8:orgid:ada"));
    }

    #[test]
    fn a_locked_option_is_not_offered() {
        for lock in ["isLocked", "isDisabled"] {
            let mut locked = answer(false, json!([]));
            locked["options"][1][lock] = json!(true);
            assert_eq!(Interpreters::from_response(&locked), None);
        }
        let mut unknown = answer(false, json!([]));
        unknown["options"][1]["currentValue"] = Value::Null;
        assert_eq!(Interpreters::from_response(&unknown), None);
    }
}

//! The device that rings on incoming calls next to the call output.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecondRinger {
    pub id: String,
    pub name: String,
}

impl SecondRinger {
    /// The device with this id, else one with this name: a system can give a device a new id.
    pub fn find_in<T>(
        &self,
        devices: impl IntoIterator<Item = T>,
        identity: impl Fn(&T) -> SecondRinger,
    ) -> Option<T> {
        let mut same_name = None;
        for device in devices {
            let SecondRinger { id, name } = identity(&device);
            if id == self.id {
                return Some(device);
            }
            if name == self.name && same_name.is_none() {
                same_name = Some(device);
            }
        }
        same_name
    }
}

#[cfg(test)]
mod tests {
    use super::SecondRinger;

    fn device(id: &str, name: &str) -> SecondRinger {
        SecondRinger {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn it_is_found_by_id_before_name() {
        let left = device("left", "Monitor");
        let right = device("right", "Monitor");
        let speakers = device("speakers", "Speakers");
        let connected = [speakers.clone(), left.clone(), right.clone()];
        let found = |ringer: SecondRinger| ringer.find_in(connected.clone(), Clone::clone);
        assert_eq!(found(right.clone()), Some(right));
        assert_eq!(found(device("new id", "Speakers")), Some(speakers));
        assert_eq!(found(device("headset", "Headset")), None);
    }
}

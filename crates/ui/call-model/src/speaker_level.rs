/// How loud the others are in the running call, on this computer only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpeakerLevel {
    /// In percent. Kept while muted, so unmuting brings it back.
    pub volume: u8,
    pub muted: bool,
}

impl Default for SpeakerLevel {
    fn default() -> Self {
        SpeakerLevel::at(100)
    }
}

impl SpeakerLevel {
    pub fn at(volume: u8) -> Self {
        SpeakerLevel {
            volume: volume.min(100),
            muted: false,
        }
    }

    /// What is played, in percent.
    pub fn heard(self) -> u8 {
        if self.muted { 0 } else { self.volume }
    }

    pub fn toggled(self) -> Self {
        match self {
            // Unmuting a volume that was dragged to zero has to be heard.
            SpeakerLevel { volume: 0, .. } => SpeakerLevel::default(),
            level => SpeakerLevel {
                muted: !level.muted,
                ..level
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SpeakerLevel;

    #[test]
    fn muting_keeps_the_volume_for_later() {
        let muted = SpeakerLevel::at(40).toggled();
        assert_eq!((muted.heard(), muted.volume), (0, 40));
        assert_eq!(muted.toggled(), SpeakerLevel::at(40));
    }

    #[test]
    fn unmuting_a_volume_of_zero_is_heard() {
        assert_eq!(SpeakerLevel::at(0).toggled().heard(), 100);
        assert_eq!(SpeakerLevel::at(200).heard(), 100);
    }
}

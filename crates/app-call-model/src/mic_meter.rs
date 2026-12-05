//! The microphone level row in the call's microphone menu: 17 segments that
//! light up with the level of the own microphone, as in Teams.

/// Segments in the row, as Teams shows them.
pub const SEGMENTS: u8 = 17;

/// The level that lights no segment, in dBFS. Below it is room noise.
const FLOOR_DB: f32 = -60.;

/// Lit segments for a WebRTC `audioLevel` (0..1, linear amplitude, 1 is full
/// scale). The segments run on a dB scale from -60 dBFS to full scale, as
/// level meters do: a linear scale would light one or two segments for
/// normal speech (around -30 to -20 dBFS, an amplitude of 0.03 to 0.1), the
/// dB scale lights about half of them.
pub fn segments(level: f32) -> u8 {
    if level.is_nan() || level <= 0. {
        return 0;
    }
    let db = 20. * level.min(1.).log10();
    let share = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0., 1.);
    // A segment lights once the level reaches it: the first one at about
    // -56.5 dBFS (one seventeenth of 60 dB above the floor), so quieter room
    // noise leaves the row dark.
    (share * f32::from(SEGMENTS)).floor() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_lights_nothing_and_full_scale_lights_everything() {
        assert_eq!(segments(0.), 0);
        assert_eq!(segments(-0.5), 0);
        assert_eq!(segments(f32::NAN), 0);
        assert_eq!(segments(0.000_5), 0);
        assert_eq!(segments(1.), SEGMENTS);
        assert_eq!(segments(3.), SEGMENTS);
    }

    #[test]
    fn normal_speech_lights_about_half() {
        // -30 dBFS and -20 dBFS: half and two thirds of 17.
        assert_eq!(segments(0.031_6), 8);
        assert_eq!(segments(0.1), 11);
        // Room noise at -55 dBFS lights one segment at most.
        assert!(segments(0.001_8) <= 1);
    }

    #[test]
    fn a_louder_level_never_lights_fewer_segments() {
        let mut last = 0;
        for step in 0..=1000 {
            let lit = segments(step as f32 / 1000.);
            assert!(lit >= last, "{step}: {lit} < {last}");
            last = lit;
        }
    }
}

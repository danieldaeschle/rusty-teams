//! The presence dot in the corner of the tray icon, as Teams shows it.

use super::TrayPresenceKind;

/// The presence colours of `status_glyph` in `crates/ui/widgets/src/views/avatar.rs`, which decides what
/// each one means, in the dark scheme's values. `theme` would answer from the tray's thread, but
/// it answers for the app's window: the panel the icon is drawn into has a shade of its own, and
/// nothing re-renders the icon when the app's changes. Dark, because that is the panel most
/// desktops have.
const AVAILABLE_DOT: [u8; 4] = [0x22, 0xc5, 0x5e, 0xff];
const BUSY_DOT: [u8; 4] = [0xef, 0x44, 0x44, 0xff];
const AWAY_DOT: [u8; 4] = [0xfb, 0xbf, 0x24, 0xff];
const OUT_OF_OFFICE_DOT: [u8; 4] = [0xc2, 0x39, 0xb3, 0xff];
const OFFLINE_DOT: [u8; 4] = [0xa1, 0xa1, 0xa6, 0xff];

/// The colour the presence puts in the corner of the tray icon. `None` leaves it plain.
pub(super) fn presence_dot(presence: TrayPresenceKind) -> Option<[u8; 4]> {
    Some(match presence {
        TrayPresenceKind::Available => AVAILABLE_DOT,
        TrayPresenceKind::Busy | TrayPresenceKind::DoNotDisturb => BUSY_DOT,
        TrayPresenceKind::Away => AWAY_DOT,
        TrayPresenceKind::OutOfOffice => OUT_OF_OFFICE_DOT,
        TrayPresenceKind::Offline => OFFLINE_DOT,
        TrayPresenceKind::Unknown => return None,
    })
}

/// `base`, a square icon, with the dot in its bottom right corner.
pub(super) fn with_dot(base: &image::RgbaImage, color: [u8; 4]) -> image::RgbaImage {
    let size = base.width() as f32;
    let mut icon = base.clone();
    let radius = size * 0.22;
    let center = size - radius - 0.5;
    for (column, row, pixel) in icon.enumerate_pixels_mut() {
        let distance =
            ((column as f32 + 0.5 - center).powi(2) + (row as f32 + 0.5 - center).powi(2)).sqrt();
        // A hard cutoff steps visibly at 22 px, where the radius is under 5 px.
        let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
        if coverage > 0.0 {
            *pixel = blend_dot(color, *pixel, coverage);
        }
    }
    icon
}

/// `coverage` of `dot` over `pixel`, source-over on straight alpha. The dot sits where the
/// icon is transparent, and a per-channel lerp there pulls the edge towards the empty pixel's
/// black, which the panel then composites as a dark fringe. `coverage` is above zero, so the
/// result's alpha is too.
fn blend_dot(dot: [u8; 4], pixel: image::Rgba<u8>, coverage: f32) -> image::Rgba<u8> {
    let under = pixel.0[3] as f32 / 255.0 * (1.0 - coverage);
    let alpha = coverage + under;
    let mix = |channel: usize| {
        let weighted = dot[channel] as f32 * coverage + pixel.0[channel] as f32 * under;
        (weighted / alpha).round() as u8
    };
    image::Rgba([mix(0), mix(1), mix(2), (alpha * 255.0).round() as u8])
}

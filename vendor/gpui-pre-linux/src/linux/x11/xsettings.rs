//! The desktop's display scale from the XSETTINGS manager.
//!
//! GNOME and KDE publish `Xft/DPI` there instead of in the X resource database, so
//! `Xft.dpi` is empty on their X11 sessions. Without this the scale fell back to the
//! monitor's physical size, which on a 14" 1080p panel is about 166 DPI: a factor of
//! 1.75 while the desktop itself runs at 1.0.

use x11rb::{
    protocol::xproto::{AtomEnum, ConnectionExt as _},
    xcb_ffi::XCBConnection,
};

const DPI_SETTING: &str = "Xft/DPI";
/// XSETTINGS stores the DPI in 1/1024 dots per inch.
const DPI_UNITS: f64 = 1024.0;
const BASE_DPI: f64 = 96.0;
const TYPE_INTEGER: u8 = 0;
const TYPE_STRING: u8 = 1;
const TYPE_COLOR: u8 = 2;

/// The scale the desktop announces through `Xft/DPI`, or `None` when no XSETTINGS
/// manager runs for this screen or it does not set a DPI.
pub(super) fn scale_factor(connection: &XCBConnection, screen_index: usize) -> Option<f32> {
    let manager = format!("_XSETTINGS_S{screen_index}");
    let selection = connection
        .intern_atom(true, manager.as_bytes())
        .ok()?
        .reply()
        .ok()?
        .atom;
    if selection == x11rb::NONE {
        return None;
    }
    let owner = connection
        .get_selection_owner(selection)
        .ok()?
        .reply()
        .ok()?
        .owner;
    if owner == x11rb::NONE {
        return None;
    }
    let property = connection
        .intern_atom(true, b"_XSETTINGS_SETTINGS")
        .ok()?
        .reply()
        .ok()?
        .atom;
    if property == x11rb::NONE {
        return None;
    }
    let data = connection
        .get_property(false, owner, property, AtomEnum::ANY, 0, u32::MAX / 4)
        .ok()?
        .reply()
        .ok()?
        .value;
    dpi_to_scale(parse_dpi(&data)?)
}

fn dpi_to_scale(dpi: f64) -> Option<f32> {
    let scale = (dpi / BASE_DPI) as f32;
    (scale.is_sign_positive() && scale.is_normal()).then_some(scale)
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    big_endian: bool,
}

impl Reader<'_> {
    fn bytes(&mut self, count: usize) -> Option<&[u8]> {
        let end = self.at.checked_add(count)?;
        let slice = self.data.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn skip_padding(&mut self, length: usize) -> Option<()> {
        self.bytes((4 - length % 4) % 4).map(|_| ())
    }

    fn u16(&mut self) -> Option<u16> {
        let bytes: [u8; 2] = self.bytes(2)?.try_into().ok()?;
        Some(if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    }

    fn u32(&mut self) -> Option<u32> {
        let bytes: [u8; 4] = self.bytes(4)?.try_into().ok()?;
        Some(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }
}

/// Read `Xft/DPI` from an `_XSETTINGS_SETTINGS` property, in dots per inch.
/// Returns `None` for malformed data or when the setting is absent.
pub(super) fn parse_dpi(data: &[u8]) -> Option<f64> {
    let big_endian = match *data.first()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let mut reader = Reader {
        data,
        at: 4,
        big_endian,
    };
    let _serial = reader.u32()?;
    let count = reader.u32()?;
    for _ in 0..count {
        let kind = *reader.bytes(2)?.first()?;
        let name_length = usize::from(reader.u16()?);
        let name = reader.bytes(name_length)?.to_vec();
        reader.skip_padding(name_length)?;
        let _last_change = reader.u32()?;
        match kind {
            TYPE_INTEGER => {
                let value = reader.u32()? as i32;
                if name == DPI_SETTING.as_bytes() {
                    return Some(f64::from(value) / DPI_UNITS);
                }
            }
            TYPE_STRING => {
                let length = reader.u32()? as usize;
                reader.bytes(length)?;
                reader.skip_padding(length)?;
            }
            TYPE_COLOR => {
                reader.bytes(8)?;
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(big_endian: bool, count: u32) -> Vec<u8> {
        let mut data = vec![u8::from(big_endian), 0, 0, 0];
        data.extend(u32_bytes(big_endian, 1));
        data.extend(u32_bytes(big_endian, count));
        data
    }

    fn u32_bytes(big_endian: bool, value: u32) -> [u8; 4] {
        if big_endian {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        }
    }

    fn setting_header(big_endian: bool, kind: u8, name: &str) -> Vec<u8> {
        let mut data = vec![kind, 0];
        let length = name.len() as u16;
        data.extend(if big_endian {
            length.to_be_bytes()
        } else {
            length.to_le_bytes()
        });
        data.extend(name.as_bytes());
        data.extend(vec![0; (4 - name.len() % 4) % 4]);
        data.extend(u32_bytes(big_endian, 1));
        data
    }

    fn integer(big_endian: bool, name: &str, value: i32) -> Vec<u8> {
        let mut data = setting_header(big_endian, TYPE_INTEGER, name);
        data.extend(u32_bytes(big_endian, value as u32));
        data
    }

    fn string(big_endian: bool, name: &str, value: &str) -> Vec<u8> {
        let mut data = setting_header(big_endian, TYPE_STRING, name);
        data.extend(u32_bytes(big_endian, value.len() as u32));
        data.extend(value.as_bytes());
        data.extend(vec![0; (4 - value.len() % 4) % 4]);
        data
    }

    #[test]
    fn reads_the_dpi_of_a_default_gnome_session() {
        for big_endian in [false, true] {
            let mut data = header(big_endian, 1);
            data.extend(integer(big_endian, "Xft/DPI", 96 * 1024));
            assert_eq!(parse_dpi(&data), Some(96.0));
        }
    }

    #[test]
    fn skips_other_settings_before_the_dpi() {
        let mut data = header(false, 3);
        data.extend(string(false, "Net/ThemeName", "Adwaita"));
        data.extend(integer(false, "Gtk/CursorThemeSize", 24));
        data.extend(integer(false, "Xft/DPI", 120 * 1024));
        assert_eq!(parse_dpi(&data), Some(120.0));
    }

    #[test]
    fn skips_color_settings() {
        let mut data = header(false, 2);
        let mut color = setting_header(false, TYPE_COLOR, "Net/Color");
        color.extend([0; 8]);
        data.extend(color);
        data.extend(integer(false, "Xft/DPI", 192 * 1024));
        assert_eq!(parse_dpi(&data), Some(192.0));
    }

    #[test]
    fn no_dpi_setting_gives_none() {
        let mut data = header(false, 1);
        data.extend(integer(false, "Gtk/CursorThemeSize", 24));
        assert_eq!(parse_dpi(&data), None);
    }

    #[test]
    fn malformed_data_gives_none() {
        assert_eq!(parse_dpi(&[]), None);
        assert_eq!(parse_dpi(&[7, 0, 0, 0]), None);
        let mut data = header(false, 1);
        data.extend(integer(false, "Xft/DPI", 96 * 1024));
        data.truncate(data.len() - 3);
        assert_eq!(parse_dpi(&data), None);
        let mut unknown = header(false, 1);
        unknown.extend(setting_header(false, 9, "Odd/Kind"));
        assert_eq!(parse_dpi(&unknown), None);
    }

    #[test]
    fn dpi_becomes_a_scale_against_96() {
        assert_eq!(dpi_to_scale(96.0), Some(1.0));
        assert_eq!(dpi_to_scale(192.0), Some(2.0));
        assert_eq!(dpi_to_scale(120.0), Some(1.25));
        assert_eq!(dpi_to_scale(0.0), None);
        assert_eq!(dpi_to_scale(-96.0), None);
    }
}

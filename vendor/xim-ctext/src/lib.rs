//! Currently only support utf8 mode

#![no_std]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

#[cfg(feature = "std")]
use std::io::{self, Write};

const UTF8_START: &[u8] = &[0x1B, 0x25, 0x47];
const UTF8_END: &[u8] = &[0x1B, 0x25, 0x40];

/// Wrapper for reduce allocation
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct CText<'s> {
    utf8: &'s str,
}

impl<'s> fmt::Debug for CText<'s> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.utf8)
    }
}

impl<'s> fmt::Display for CText<'s> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.utf8)
    }
}

impl<'s> CText<'s> {
    pub const fn new(utf8: &'s str) -> Self {
        Self { utf8 }
    }

    pub const fn len(self) -> usize {
        self.utf8.len() + UTF8_START.len() + UTF8_END.len()
    }

    #[cfg(feature = "std")]
    pub fn write(self, mut out: impl Write) -> io::Result<usize> {
        let mut writed = 0;
        writed += out.write(UTF8_START)?;
        writed += out.write(self.utf8.as_bytes())?;
        writed += out.write(UTF8_END)?;
        Ok(writed)
    }
}

/// Encoding utf8 to COMPOUND_TEXT with utf8 escape
pub fn utf8_to_compound_text(text: &str) -> Vec<u8> {
    let mut ret = Vec::with_capacity(text.len() + 6);
    ret.extend_from_slice(UTF8_START);
    ret.extend_from_slice(text.as_bytes());
    ret.extend_from_slice(UTF8_END);
    ret
}

#[derive(Debug, Clone)]
pub enum DecodeError {
    InvalidEncoding,
    UnsupportedEncoding,
    Utf8Error(alloc::string::FromUtf8Error),
}

impl From<alloc::string::FromUtf8Error> for DecodeError {
    fn from(err: alloc::string::FromUtf8Error) -> Self {
        DecodeError::Utf8Error(err)
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEncoding => write!(f, "Invalid compound text"),
            Self::UnsupportedEncoding => write!(f, "This encoding is not supported yet"),
            Self::Utf8Error(e) => write!(f, "Not a valid utf8 {}", e),
        }
    }
}

// rusty-teams patch: decoding never fails. zed-xim calls `expect` on the result, so an
// error here closed the whole app on a key press (a dead key on the US international
// layout sends ´ as the bare ISO-8859-1 byte 0xB4). Unknown or broken text is decoded
// lossily instead. The `Result` stays for the zed-xim API.
pub fn compound_text_to_utf8(bytes: &[u8]) -> Result<String, DecodeError> {
    let mut segments = bytes.split(|&byte| byte == 0x1B);
    // Text before the first escape is ISO-8859-1. UTF-8 is tried first for servers
    // that send raw UTF-8.
    let first = segments.next().unwrap_or_default();
    let mut result = match core::str::from_utf8(first) {
        Ok(text) => String::from(text),
        Err(_) => encoding_rs::mem::decode_latin1(first).into_owned(),
    };
    for segment in segments {
        result.push_str(&decode_escaped(segment));
    }
    Ok(result)
}

/// Decodes one segment that follows an ESC: the escape sequence, then its text.
fn decode_escaped(segment: &[u8]) -> String {
    match segment {
        // ESC % G: UTF-8, ended by ESC % @ (its own segment)
        [0x25, 0x47, text @ ..] => String::from_utf8_lossy(text).into_owned(),
        // ESC % @: back to ISO-8859-1. ESC ( F: a 94 character set (ASCII) in GL.
        [0x25, 0x40, text @ ..] | [0x28, _, text @ ..] => {
            encoding_rs::mem::decode_latin1(text).into_owned()
        }
        // ESC - F: the right half of an ISO-8859 part in GR
        [0x2D, set, text @ ..] => match iso_8859(*set) {
            Some(encoding) => encoding.decode_without_bom_handling(text).0.into_owned(),
            None => encoding_rs::mem::decode_latin1(text).into_owned(),
        },
        // ESC $ ( F in GL or ESC $ ) F in GR: a 94x94 set, read as its EUC form
        [0x24, 0x28 | 0x29, set, text @ ..] => {
            let encoding = match set {
                0x41 => encoding_rs::GBK,
                0x42 => encoding_rs::EUC_JP,
                0x43 => encoding_rs::EUC_KR,
                _ => return String::from_utf8_lossy(text).into_owned(),
            };
            let euc: Vec<u8> = text
                .iter()
                .map(|&byte| {
                    if (0x21..=0x7E).contains(&byte) {
                        byte | 0x80
                    } else {
                        byte
                    }
                })
                .collect();
            encoding.decode_without_bom_handling(&euc).0.into_owned()
        }
        _ => String::from_utf8_lossy(segment).into_owned(),
    }
}

fn iso_8859(set: u8) -> Option<&'static encoding_rs::Encoding> {
    Some(match set {
        0x42 => encoding_rs::ISO_8859_2,
        0x43 => encoding_rs::ISO_8859_3,
        0x44 => encoding_rs::ISO_8859_4,
        0x46 => encoding_rs::ISO_8859_7,
        0x47 => encoding_rs::ISO_8859_6,
        0x48 => encoding_rs::ISO_8859_8,
        0x4C => encoding_rs::ISO_8859_5,
        0x4D => encoding_rs::WINDOWS_1254,
        0x56 => encoding_rs::ISO_8859_10,
        0x59 => encoding_rs::ISO_8859_13,
        0x5F => encoding_rs::ISO_8859_14,
        0x62 => encoding_rs::ISO_8859_15,
        0x66 => encoding_rs::ISO_8859_16,
        // 0x41 is ISO-8859-1 itself
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn korean() {
        const UTF8: &str = "가나다";
        const COMP: &[u8] = &[
            27, 37, 71, 234, 176, 128, 235, 130, 152, 235, 139, 164, 27, 37, 64,
        ];
        assert_eq!(crate::utf8_to_compound_text(UTF8), COMP);
        assert_eq!(crate::compound_text_to_utf8(COMP).unwrap(), UTF8);
    }

    #[test]
    fn iso_2011_jp() {
        const UTF8: &str = "東京";
        const COMP: &[u8] = &[27, 36, 40, 66, 69, 108, 53, 126];
        assert_eq!(crate::compound_text_to_utf8(COMP).unwrap(), UTF8);
    }

    fn decode(bytes: &[u8]) -> alloc::string::String {
        crate::compound_text_to_utf8(bytes).unwrap()
    }

    #[test]
    fn unescaped_latin1_dead_key() {
        assert_eq!(decode(&[0xB4]), "´");
        assert_eq!(decode(&[0x27, 0xE9]), "'é");
        assert_eq!(decode("é".as_bytes()), "é");
        assert_eq!(decode(b"%Gx"), "%Gx");
    }

    #[test]
    fn short_or_unterminated_utf8() {
        assert_eq!(decode(&[0x1B, 0x25, 0x47]), "");
        assert_eq!(decode(&[0x1B, 0x25, 0x47, 0x61]), "a");
        assert_eq!(decode(&[0x1B, 0x25, 0x47, 0xC3, 0xA9]), "é");
        assert_eq!(
            decode(&[0x1B, 0x25, 0x47, 0xB4, 0x1B, 0x25, 0x40]),
            "\u{FFFD}"
        );
    }

    #[test]
    fn iso_8859_right_halves() {
        // ESC - F Greek ά, ESC - L Cyrillic д, ESC - B Latin-2 ő
        assert_eq!(decode(&[0x1B, 0x2D, 0x46, 0xDC]), "ά");
        assert_eq!(decode(&[0x1B, 0x2D, 0x4C, 0xD4]), "д");
        assert_eq!(decode(&[0xE9, 0x1B, 0x2D, 0x42, 0xF5]), "éő");
    }

    #[test]
    fn multibyte_sets_in_gl_and_gr() {
        // 東 in ESC $ ) B (GR) and 가 in ESC $ ( C (GL)
        assert_eq!(decode(&[0x1B, 0x24, 0x29, 0x42, 0xC5, 0xEC]), "東");
        assert_eq!(decode(&[0x1B, 0x24, 0x28, 0x43, 0x30, 0x21]), "가");
    }

    #[test]
    fn never_panics_on_short_input() {
        let bytes = [
            0x1B, 0x24, 0x25, 0x28, 0x29, 0x2D, 0x40, 0x41, 0x42, 0x47, 0x80, 0xB4, 0xFF,
        ];
        for &a in &bytes {
            for &b in &bytes {
                for &c in &bytes {
                    for &d in &bytes {
                        let _ = decode(&[a, b, c, d]);
                    }
                }
            }
        }
    }
}

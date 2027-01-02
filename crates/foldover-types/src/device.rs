use std::fmt;
use std::str::FromStr;

/// Longest name a computer may announce, in bytes.
pub const MAX_DEVICE_NAME_BYTES: usize = 256;

/// What to call a computer that reports no usable name. Macs pair with
/// Macs; on any other system the computer at either end can be anything.
pub const UNNAMED_COMPUTER: &str = if cfg!(target_os = "macos") {
    "Mac"
} else {
    "Computer"
};

/// The name to show for a computer that announced `name`: without control
/// characters and the usual invisible and bidirectional format
/// characters, and `UNNAMED_COMPUTER` when nothing is left or the name is
/// longer than `MAX_DEVICE_NAME_BYTES`.
///
/// This keeps a name readable; it is not a complete defence against
/// look-alike names. Pairing confirms a code and pins a device ID, never
/// a name.
pub fn device_name(announced: &str) -> String {
    let name: String = announced.chars().filter(|c| !invisible(*c)).collect();
    if name.trim().is_empty() || name.len() > MAX_DEVICE_NAME_BYTES {
        UNNAMED_COMPUTER.to_owned()
    } else {
        name
    }
}

/// Another Mac running Foldover, named by its certificate fingerprint
/// (PLAN.md §4.11): pairing pins it, and every later connection must
/// present the same certificate.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DeviceId([u8; Self::BYTE_LEN]);

impl DeviceId {
    pub const BYTE_LEN: usize = 32;

    pub const fn from_bytes(bytes: [u8; Self::BYTE_LEN]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; Self::BYTE_LEN] {
        &self.0
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct InvalidDeviceId;

impl fmt::Display for InvalidDeviceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("A device ID is 64 lowercase hex digits")
    }
}

impl std::error::Error for InvalidDeviceId {}

impl FromStr for DeviceId {
    type Err = InvalidDeviceId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.as_bytes();
        if text.len() != Self::BYTE_LEN * 2 {
            return Err(InvalidDeviceId);
        }
        let digit = |value: u8| match value {
            b'0'..=b'9' => Ok(value - b'0'),
            b'a'..=b'f' => Ok(value - b'a' + 10),
            _ => Err(InvalidDeviceId),
        };
        let mut bytes = [0; Self::BYTE_LEN];
        let (pairs, _) = text.as_chunks::<2>();
        for (byte, pair) in bytes.iter_mut().zip(pairs) {
            *byte = digit(pair[0])? * 16 + digit(pair[1])?;
        }
        Ok(Self(bytes))
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Control characters, bidirectional controls, line and paragraph
/// separators, and zero-width characters that join nothing. A name comes
/// from another computer, and these can make it look blank, split, or
/// like another computer's name. U+200C and U+200D stay: they join
/// letters in Persian and Indic scripts, and emoji sequences.
fn invisible(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061c}' | '\u{200b}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_and_rejects_other_text() {
        let id = DeviceId::from_bytes([0xa5; DeviceId::BYTE_LEN]);
        assert_eq!(id.to_string().parse(), Ok(id));
        for text in ["", "a5", &"A".repeat(64), &"g".repeat(64), &"0".repeat(65)] {
            assert_eq!(text.parse::<DeviceId>(), Err(InvalidDeviceId));
        }
    }

    #[test]
    fn a_computer_without_a_usable_name_keeps_a_name_to_show() {
        assert_eq!(device_name("Studio iMac"), "Studio iMac");
        // A name is compared and shown, so what cannot be seen, or
        // reorders what can, never reaches it.
        assert_eq!(device_name("Studio\n\u{7f}iMac"), "StudioiMac");
        assert_eq!(device_name("a\u{202e}cpm.exe"), "acpm.exe");
        assert_eq!(device_name("a\u{2066}b\u{2069}c\u{200b}"), "abc");
        assert_eq!(device_name("Studio\u{2028}iMac"), "StudioiMac");
        assert_eq!(device_name("a\u{200e}b\u{200f}c\u{2060}d\u{feff}"), "abcd");
        assert_eq!(device_name("\u{061c}"), UNNAMED_COMPUTER);
        // Joining characters are part of the name.
        assert_eq!(
            device_name("family \u{1f468}\u{200d}\u{1f469}"),
            "family \u{1f468}\u{200d}\u{1f469}"
        );
        assert_eq!(
            device_name("\u{6a9}\u{200c}\u{645}\u{627}\u{646}"),
            "\u{6a9}\u{200c}\u{645}\u{627}\u{646}"
        );
        for empty in ["", "  \t", "\u{85}"] {
            assert_eq!(device_name(empty), UNNAMED_COMPUTER, "{empty:?}");
        }
        let longest = "a".repeat(MAX_DEVICE_NAME_BYTES);
        assert_eq!(device_name(&longest), longest);
        assert_eq!(device_name(&format!("{longest}a")), UNNAMED_COMPUTER);
        // Bytes are counted, not characters.
        assert_eq!(
            device_name(&"ä".repeat(MAX_DEVICE_NAME_BYTES / 2)),
            "ä".repeat(128)
        );
        assert_eq!(
            device_name(&"ä".repeat(MAX_DEVICE_NAME_BYTES / 2 + 1)),
            UNNAMED_COMPUTER
        );
        if cfg!(target_os = "macos") {
            assert_eq!(UNNAMED_COMPUTER, "Mac");
        } else {
            assert_eq!(UNNAMED_COMPUTER, "Computer");
        }
    }
}

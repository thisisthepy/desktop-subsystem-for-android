//! GUIDs, which name each start of a guest's kernel and so the pipes of its devices.
//!
//! This module has no Windows dependency, so the parsing is tested on every platform.

use std::fmt;
use std::str::FromStr;

/// A GUID with the in-memory layout of the Windows `GUID` structure.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Guid {
        Guid {
            data1,
            data2,
            data3,
            data4,
        }
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = &self.data4;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.data1, self.data2, self.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
        )
    }
}

/// Why a string is not a GUID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseGuidError(pub String);

impl fmt::Display for ParseGuidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a GUID (expected xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx)",
            self.0
        )
    }
}

impl std::error::Error for ParseGuidError {}

impl FromStr for Guid {
    type Err = ParseGuidError;

    /// Parses `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, with or without braces, in any case.
    fn from_str(text: &str) -> Result<Guid, ParseGuidError> {
        let error = || ParseGuidError(text.to_string());
        let inner = text.trim();
        let inner = inner
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix('}'))
            .unwrap_or(inner);
        let groups: Vec<&str> = inner.split('-').collect();
        let lengths = [8, 4, 4, 4, 12];
        if groups.len() != lengths.len()
            || groups.iter().zip(lengths).any(|(group, len)| {
                group.len() != len || !group.chars().all(|c| c.is_ascii_hexdigit())
            })
        {
            return Err(error());
        }
        let data1 = u32::from_str_radix(groups[0], 16).map_err(|_| error())?;
        let data2 = u16::from_str_radix(groups[1], 16).map_err(|_| error())?;
        let data3 = u16::from_str_radix(groups[2], 16).map_err(|_| error())?;
        let tail = format!("{}{}", groups[3], groups[4]);
        let mut data4 = [0u8; 8];
        for (i, byte) in data4.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&tail[i * 2..i * 2 + 2], 16).map_err(|_| error())?;
        }
        Ok(Guid {
            data1,
            data2,
            data3,
            data4,
        })
    }
}

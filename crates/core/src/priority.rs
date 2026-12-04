//! Result priority classes.
//!
//! The reference engine buckets every indexed entry into one of five
//! priorities driven by user rules (folder, attribute, name regex, extension).
//! `Ignored` entries never surface; `Low` ones only when explicitly requested.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Priority {
    Ignored = 0,
    Low = 1,
    #[default]
    Normal = 2,
    /// Assigned by built-in rules (e.g. Start Menu, Desktop) above `Normal`
    /// but below anything the user explicitly promoted.
    InternalHigh = 3,
    High = 4,
}

impl Priority {
    pub const ALL: [Priority; 5] = [
        Priority::Ignored,
        Priority::Low,
        Priority::Normal,
        Priority::InternalHigh,
        Priority::High,
    ];

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Priority> {
        match v {
            0 => Some(Priority::Ignored),
            1 => Some(Priority::Low),
            2 => Some(Priority::Normal),
            3 => Some(Priority::InternalHigh),
            4 => Some(Priority::High),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Ignored => "ignored",
            Priority::Low => "low",
            Priority::Normal => "normal",
            Priority::InternalHigh => "internal-high",
            Priority::High => "high",
        }
    }
}

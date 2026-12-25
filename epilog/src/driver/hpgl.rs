//! HP-GL (vector) commands supported by Epilog laser cutters.
//!
//! <https://en.wikipedia.org/wiki/HP-GL>

use std::fmt::{Display, Formatter};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HpglCommand {
    Initialize,

    /// Turn off laser.
    PenUp,
    /// Turn on laser.
    PenDown,

    /// Laser power on scale 0-100.
    Power(u8),
    /// Laser speed on scale 0-100.
    Speed(u8),
    /// Laser pulse frequency in Hertz.
    Frequency(u16),
    /// Air assist override for vector passes:
    ///
    /// - `Some(false)` = force off
    /// - `Some(true)` = force on
    /// - `None` = use machine default setting
    AirAssist(Option<bool>),
}

impl Display for HpglCommand {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Initialize => f.write_str("IN"),
            Self::PenUp => f.write_str("PU"),
            Self::PenDown => f.write_str("PD"),
            Self::Power(power) => write!(f, "YP{power}"),
            Self::Speed(speed) => write!(f, "ZS{speed}"),
            Self::Frequency(frequency) => write!(f, "XR{frequency}"),
            Self::AirAssist(mode) => {
                let code: u8 = match mode {
                    Some(false) => 0,
                    Some(true) => 1,
                    None => 2,
                };
                write!(f, "WA{code}")
            }
        }
    }
}

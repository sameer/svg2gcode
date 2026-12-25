//! PCL (raster) commands supported by Epilog laser cutters.
//!
//! <https://en.wikipedia.org/wiki/Printer_Command_Language>

use std::fmt::Display;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionMode {
    /// 1-bit mode for standard on/off engraving using TIFF PackBits (2).
    Bitmap(u8),
    /// 8-bit mode for engraving with power modulation.
    Grayscale3D,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PclCommand {
    /// Laser power on scale 0-100.
    Power(u8),
    /// Laser speed on scale 0-100.
    Speed(u8),
    /// Enable or disable job autofocus (`0` = no-op/off, `1` = on).
    ///
    /// Note: Epilog Mini treats `<esc>&y#A` as a boolean flag,
    /// sadly there is no Z-focus offset support.
    AutoFocus(bool),
    /// Air assist override for raster passes:
    ///
    /// - `Some(false)`: force off
    /// - `Some(true)`: force on
    /// - `None`: use machine air assist setting chosen in the user control panel.
    AirAssist(Option<bool>),
    /// Job and raster resolution in DPI.
    ///
    /// Supported firmware values: 75, 150, 200, 300, 400, 600, 800, 1200.
    Dpi(u32),
    /// Coordinate system X extent.
    Width(u32),
    /// Coordinate system Y extent.
    Height(u32),
    /// The [`CompressionMode`] for rasters.
    Compression(CompressionMode),
    /// Controls whether engraving begins at the bottom or top of the raster.
    ///
    /// Requires that the raster be reoriented, but supposedly results in cleaner finishes if the exhaust system is at the back of the machine?
    Direction { bottom_up: bool },
    /// All following input is raster data until [`Self::EndRaster`].
    StartRaster,
    /// End of raster data.
    EndRaster,

    /// Laser horizontal position for upcoming raster data.
    PositionX(u32),
    /// Laser vertical position for upcoming raster data.
    PositionY(u32),

    /// Raster row width where positive = left-to-right, negative = right-to-left.
    ///
    /// 3d mode = number of pixels
    /// binary mode = number of bytes (multiple of 8 pixels)
    RasterRowWidth(i32),
    /// Raster byte count followed immediately by that many raw bytes.
    RasterData(usize),
}

impl Display for PclCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "\x1B")?;
        match *self {
            Self::Power(power) => write!(f, "&y{power}P"),
            Self::Speed(speed) => write!(f, "&z{speed}S"),
            Self::AutoFocus(enabled) => write!(f, "&y{}A", u8::from(enabled)),
            Self::AirAssist(mode) => {
                write!(
                    f,
                    "&z{}A",
                    match mode {
                        Some(false) => 0u8,
                        Some(true) => 1u8,
                        None => 2u8,
                    }
                )
            }
            Self::Dpi(dpi) => write!(f, "*t{dpi}R"),
            Self::Width(width) => write!(f, "*r{width}S"),
            Self::Height(height) => write!(f, "*r{height}T"),
            Self::Compression(CompressionMode::Bitmap(method)) => write!(f, "*b{method}M"),
            Self::Compression(CompressionMode::Grayscale3D) => f.write_str("*b7MLT"),
            Self::Direction { bottom_up } => write!(f, "&y{}O", u8::from(bottom_up)),
            Self::StartRaster => f.write_str("*r1A"),
            Self::EndRaster => f.write_str("*rC"),
            Self::PositionX(x) => write!(f, "*p{x}X"),
            Self::PositionY(y) => write!(f, "*p{y}Y"),
            Self::RasterRowWidth(n) => write!(f, "*b{n}A"),
            Self::RasterData(n) => write!(f, "*b{n}W"),
        }
    }
}

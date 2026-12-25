//! Translates commands to HP-GL / PCL.
//!
//! Currently, this is very Epilog-specific.

use std::io::{self, Read, Write};

use crate::{
    driver::{
        hpgl::HpglCommand,
        pcl::{CompressionMode, PclCommand},
    },
    packbits,
};

mod hpgl;
mod pcl;

pub struct EpilogDriver<W: Write> {
    writer: W,
    dpi: u32,
    is_pen_down: bool,
    in_hpgl_mode: bool,
    current_power: Option<u8>,
    current_speed: Option<u8>,
    current_freq: Option<u16>,
    current_air_assist: Option<bool>,
    /// Raster scan direction flips after each non-blank line.
    left_to_right: bool,
    /// 3D raster power level, used when writing 3D lines.
    raster_power: u8,
    /// Reusable scratch buffer for right-to-left reversed raster rows.
    row_scratch: Vec<u8>,
    /// Reusable scratch buffer for PackBits-encoded raster rows.
    encode_scratch: Vec<u8>,
}

impl<W: Write> EpilogDriver<W> {
    pub fn new(writer: W, dpi: u32) -> Self {
        Self {
            writer,
            dpi,
            is_pen_down: false,
            in_hpgl_mode: false,
            current_power: None,
            current_speed: None,
            current_freq: None,
            current_air_assist: None,
            left_to_right: true,
            raster_power: 0,
            row_scratch: Vec::new(),
            encode_scratch: Vec::new(),
        }
    }

    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    /// Consume the driver and return the underlying writer.
    pub fn into_inner(self) -> W {
        self.writer
    }

    /// Writes the PJL header and minimal PCL job initialization.
    pub fn begin_job(&mut self, title: &str, autofocus: bool) -> io::Result<()> {
        // Strip control characters (newlines, ESC, NUL, etc.) that would break the PJL NAME= line.
        let title: String = title.chars().filter(|c| !c.is_control()).collect();
        write!(self.writer, "\x1B%-12345X@PJL JOB NAME={title}\r\n")?;
        write!(self.writer, "\x1BE@PJL ENTER LANGUAGE=PCL\r\n")?;
        if autofocus {
            write!(self.writer, "{}", PclCommand::AutoFocus(true))?;
        }
        write!(self.writer, "{}", PclCommand::Dpi(self.dpi))?;
        // Epilog Mini firmware hangs on GO if job DPI or PCL raster speed is 0.
        write!(self.writer, "{}", PclCommand::Speed(100))?;
        Ok(())
    }

    /// Switch from PCL to HPGL.
    fn enter_hpgl(&mut self) -> io::Result<()> {
        if !self.in_hpgl_mode {
            write!(self.writer, "\x1B%1B{};", HpglCommand::Initialize)?;
            self.in_hpgl_mode = true;
            // Settings are no longer valid after inits.
            self.current_power = None;
            self.current_speed = None;
            self.current_freq = None;
            self.current_air_assist = None;
        }
        Ok(())
    }

    /// Switch back to PCL.
    ///
    /// Note: Epilog Mini firmware (`HPGLJobInterpreter::processJob`) exits HP-GL on
    /// `\x1B%0B` (or `\x1BE`), ignoring standard PCL5 `\x1B%1A`.
    fn exit_hpgl(&mut self) -> io::Result<()> {
        if self.in_hpgl_mode {
            if self.is_pen_down {
                write!(self.writer, ";{};", HpglCommand::PenUp)?;
                self.is_pen_down = false;
            }
            write!(self.writer, "\x1B%0B")?;
            self.in_hpgl_mode = false;
        }
        Ok(())
    }

    /// Apply vector parameters all in one go.
    pub fn set_vector_settings(
        &mut self,
        power: u8,
        speed: u8,
        freq: u16,
        air_assist: Option<bool>,
    ) -> io::Result<()> {
        self.enter_hpgl()?;
        if self.is_pen_down {
            write!(self.writer, ";{};", HpglCommand::PenUp)?;
            self.is_pen_down = false;
        }
        if self.current_air_assist != air_assist {
            write!(self.writer, "{};", HpglCommand::AirAssist(air_assist))?;
            self.current_air_assist = air_assist;
        }
        if self.current_freq != Some(freq) {
            write!(self.writer, "{};", HpglCommand::Frequency(freq))?;
            self.current_freq = Some(freq);
        }
        if self.current_power != Some(power) {
            write!(self.writer, "{};", HpglCommand::Power(power))?;
            self.current_power = Some(power);
        }
        if self.current_speed != Some(speed) {
            write!(self.writer, "{};", HpglCommand::Speed(speed))?;
            self.current_speed = Some(speed);
        }
        Ok(())
    }

    pub fn move_to(&mut self, x: i32, y: i32) -> io::Result<()> {
        self.enter_hpgl()?;
        // Terminate open pen down sequence.
        if self.is_pen_down {
            write!(self.writer, ";")?;
        }
        write!(self.writer, "{}{x},{y};", HpglCommand::PenUp)?;
        self.is_pen_down = false;
        Ok(())
    }

    pub fn line_to(&mut self, x: i32, y: i32) -> io::Result<()> {
        self.enter_hpgl()?;
        if self.is_pen_down {
            write!(self.writer, ",{x},{y}")?;
        } else {
            write!(self.writer, "{}{x},{y}", HpglCommand::PenDown)?;
            self.is_pen_down = true;
        }
        Ok(())
    }

    /// Set up and start a binary raster block.
    pub fn begin_raster(
        &mut self,
        power: u8,
        speed: u8,
        x_max: u32,
        y_max: u32,
        bottom_up: bool,
        air_assist: Option<bool>,
    ) -> io::Result<()> {
        self.begin_raster_with_mode(
            power,
            speed,
            x_max,
            y_max,
            bottom_up,
            air_assist,
            CompressionMode::Bitmap(2),
        )
    }

    /// Set up and start 3D (grayscale) engraving.
    pub fn begin_raster_3d(
        &mut self,
        power: u8,
        speed: u8,
        x_max: u32,
        y_max: u32,
        bottom_up: bool,
        air_assist: Option<bool>,
    ) -> io::Result<()> {
        self.raster_power = power;
        self.begin_raster_with_mode(
            power,
            speed,
            x_max,
            y_max,
            bottom_up,
            air_assist,
            CompressionMode::Grayscale3D,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_raster_with_mode(
        &mut self,
        power: u8,
        speed: u8,
        x_max: u32,
        y_max: u32,
        bottom_up: bool,
        air_assist: Option<bool>,
        compression: CompressionMode,
    ) -> io::Result<()> {
        self.exit_hpgl()?;
        self.left_to_right = true;
        for cmd in [
            PclCommand::Dpi(self.dpi),
            PclCommand::Power(power),
            PclCommand::Speed(speed),
            PclCommand::AirAssist(air_assist),
            PclCommand::Height(y_max),
            PclCommand::Width(x_max),
            PclCommand::Compression(compression),
            PclCommand::Direction { bottom_up },
            PclCommand::StartRaster,
        ] {
            write!(self.writer, "{cmd}")?;
        }
        Ok(())
    }

    /// Write a row of binary raster data.
    ///
    /// `data` is a 1-bit-per-pixel bitstream (MSB first) where each byte encodes 8 pixels.
    /// `x` is the pixel coordinate of the first bit in `data`.
    ///
    /// Raster width must be a multiple of 8, so zero-padding is done internally.
    /// Scan direction alternates after each line.
    pub fn write_raster_line(&mut self, x: u32, y: u32, data: &[u8]) -> io::Result<()> {
        let Some((lead, data)) = trim_zeros(data) else {
            return Ok(());
        };
        let x = x + lead as u32 * 8;
        if self.left_to_right {
            packbits::encode_into(data, &mut self.encode_scratch);
        } else {
            // Reversing direction requires reversing both the bytes and bits.
            self.row_scratch.clear();
            self.row_scratch
                .extend(data.iter().copied().map(u8::reverse_bits).rev());
            packbits::encode_into(&self.row_scratch, &mut self.encode_scratch);
        }
        self.flush_encoded_row(x, y, data.len())
    }

    /// Write one row of 3D raster data.
    ///
    /// `data` is one byte per pixel; each byte is 0-255 of the overall raster power level.
    /// `x` is the pixel coordinate of the first byte in `data`.
    ///
    /// Leading/trailing zeros are stripped, and blank lines are skipped.
    /// Scan direction alternates automatically after each line.
    pub fn write_raster_line_3d(&mut self, x: u32, y: u32, data: &[u8]) -> io::Result<()> {
        let Some((lead, data)) = trim_zeros(data) else {
            return Ok(());
        };
        let x = x + lead as u32;
        if self.left_to_right {
            packbits::encode_into(data, &mut self.encode_scratch);
        } else {
            self.row_scratch.clear();
            self.row_scratch.extend(data.iter().copied().rev());
            packbits::encode_into(&self.row_scratch, &mut self.encode_scratch);
        }
        self.flush_encoded_row(x, y, data.len())
    }

    /// Emit position, signed row width, PackBits-encoded payload (already in `self.encode_scratch`)
    /// with 8-byte alignment, and flip scan direction.
    fn flush_encoded_row(&mut self, x: u32, y: u32, raw_len: usize) -> io::Result<()> {
        let signed_width = if self.left_to_right {
            raw_len as i32
        } else {
            -(raw_len as i32)
        };
        for cmd in [
            PclCommand::PositionX(x),
            PclCommand::PositionY(y),
            PclCommand::RasterRowWidth(signed_width),
        ] {
            write!(self.writer, "{cmd}")?;
        }

        let encoded_len = self.encode_scratch.len();
        let padded_len = encoded_len.div_ceil(8) * 8;
        write!(self.writer, "{}", PclCommand::RasterData(padded_len))?;
        self.writer.write_all(&self.encode_scratch)?;

        // PackBits no-op padding (0x80 = 128)
        let padding = padded_len - encoded_len;
        if padding > 0 {
            io::copy(&mut io::repeat(128).take(padding as u64), &mut self.writer)?;
        }

        self.left_to_right = !self.left_to_right;
        Ok(())
    }

    pub fn end_raster(&mut self) -> io::Result<()> {
        write!(self.writer, "{}", PclCommand::EndRaster)?;
        Ok(())
    }

    pub fn end_job(&mut self) -> io::Result<()> {
        if self.in_hpgl_mode {
            if self.is_pen_down {
                write!(self.writer, ";{};", HpglCommand::PenUp)?;
                self.is_pen_down = false;
            }
            // ESC E exits HP-GL directly without needing an intermediate HP-GL exit escape.
            self.in_hpgl_mode = false;
        }
        write!(self.writer, "\x1BE\x1B%-12345X@PJL EOJ \r\n")?;
        // After `@PJL EOJ`, Epilog's LPDJobServer reads 7 bytes looking for `&NPg&\r\n`
        // plus 1 null-terminator byte before sending its final ACK.
        self.writer.write_all(&[0u8; 8])?;
        self.writer.flush()
    }
}

/// Strip leading and trailing zero bytes.
fn trim_zeros(data: &[u8]) -> Option<(usize, &[u8])> {
    let start = data.iter().position(|&b| b != 0)?;
    let end = data.iter().rposition(|&b| b != 0)?;
    Some((start, data.get(start..=end)?))
}

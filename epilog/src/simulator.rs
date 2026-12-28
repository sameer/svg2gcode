//! Firmware-accurate simulator for Epilog Mini jobs.
//!
//! [`Simulator::parse`] consumes a byte slice produced by [`EpilogDriver`] and returns the
//! sequence of [`LaserEvent`]s that the Epilog Legend Mini firmware would interpret.

use std::str;

use crate::packbits;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Raster engraving mode.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RasterMode {
    #[default]
    Bitmap,
    Greyscale3D,
}

/// A laser operation decoded from the PCL/HPGL/PJL byte stream.
#[derive(Debug, Clone, PartialEq)]
pub enum LaserEvent {
    /// `@PJL JOB NAME={title}`
    JobStart { title: String },
    /// `@PJL EOJ`
    JobEnd,

    /// Combined HPGL vector settings. Emitted once per logical settings block,
    /// just before the first `MoveTo` or `LineTo` that uses them.
    VectorSettings {
        power: u8,
        speed: u8,
        freq: u16,
        /// `Some(true)` = forced on (`WA1`), `Some(false)` = forced off (`WA0`),
        /// `None` = defer to machine front-panel vector air assist (`WA2` or default).
        air_assist: Option<bool>,
    },
    /// `<esc>&y#A` with non-zero value — enable job autofocus.
    Autofocus,
    /// `PU{x},{y}` — pen-up move to absolute device dots.
    MoveTo { x: i32, y: i32 },
    /// `PD{x},{y}` (or `,{x},{y}` continuation) — pen-down line.
    LineTo { x: i32, y: i32 },

    /// `PM0` — enter HPGL polygon mode; subsequent PU/PD define the fill boundary.
    BeginPolygonMode,
    /// `FP` — fill the accumulated polygon buffer.
    FillPolygon,

    /// Raster block started (`*r1A`).
    BeginRaster {
        power: u8,
        speed: u8,
        /// Width in device dots (`*r{n}S`).
        width: u32,
        /// Height in device dots (`*r{n}T`).
        height: u32,
        /// Resolution in DPI (`*t{n}R`).
        dpi: u32,
        bottom_up: bool,
        mode: RasterMode,
        /// `Some(true)` = forced on (`&z1A`), `Some(false)` = forced off (`&z0A`),
        /// `None` = defer to machine front-panel raster air assist (`&z2A` or default).
        air_assist: Option<bool>,
    },
    /// One PackBits-decoded raster row (`*b{n}A` + `*b{n}W`).
    ///
    /// If `rtl` is true the row width argument was negative (right-to-left scan).
    RasterRow {
        x: u32,
        y: u32,
        rtl: bool,
        data: Box<[u8]>,
    },
    /// `*rC` — end of raster block.
    EndRaster,
}

/// Parse error returned by [`Simulator::parse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub offset: usize,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "parse error at offset {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for ParseError {}

/// Parses an Epilog PCL job byte stream into a list of [`LaserEvent`]s.
pub struct Simulator;

impl Simulator {
    pub fn parse(data: &[u8]) -> Result<Vec<LaserEvent>, ParseError> {
        ParserState::new(data).run()
    }
}

// ---------------------------------------------------------------------------
// Parser internals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Pcl,
    Hpgl,
}

#[derive(Debug, Default)]
struct RasterAccum {
    power: u8,
    speed: u8,
    width: u32,
    height: u32,
    dpi: u32,
    bottom_up: bool,
    mode: RasterMode,
    air_assist: Option<bool>,
}

struct ParserState<'a> {
    data: &'a [u8],
    pos: usize,
    mode: Mode,
    seen_job_start: bool,
    /// Job-level DPI (`*t#R`), persisted across raster blocks.
    job_dpi: u32,
    /// Job-level raster speed (`&z#S`), persisted across raster blocks.
    job_raster_speed: u8,
    in_raster: bool,
    raster: RasterAccum,
    row_x: u32,
    row_y: u32,
    row_width: Option<i32>,
    vec_power: Option<u8>,
    vec_speed: Option<u8>,
    vec_freq: Option<u16>,
    vec_air_assist: Option<bool>,
    settings_changed: bool,
    pen_down: bool,
}

impl<'a> ParserState<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            mode: Mode::Pcl,
            seen_job_start: false,
            job_dpi: 0,
            job_raster_speed: 0,
            in_raster: false,
            raster: RasterAccum::default(),
            row_x: 0,
            row_y: 0,
            row_width: None,
            vec_power: None,
            vec_speed: None,
            vec_freq: Some(2500),
            vec_air_assist: None,
            settings_changed: false,
            pen_down: false,
        }
    }

    fn err(&self, msg: impl Into<String>) -> ParseError {
        ParseError {
            offset: self.pos,
            message: msg.into(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn consume(&mut self) -> Option<u8> {
        let b = self.data.get(self.pos).copied();
        if b.is_some() {
            self.pos += 1;
        }
        b
    }

    fn remaining(&self) -> &[u8] {
        self.data.get(self.pos..).unwrap_or_default()
    }

    /// Read an optional sign and ASCII digits, returning the signed value.
    /// Returns `None` if no digits are present (leaves position unchanged).
    fn read_integer(&mut self) -> Option<i32> {
        let neg = match self.peek() {
            Some(b'-') => {
                self.pos += 1;
                true
            }
            Some(b'+') => {
                self.pos += 1;
                false
            }
            _ => false,
        };
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            if neg {
                self.pos -= 1; // back up consumed '-'
            }
            return None;
        }
        let s = self
            .data
            .get(start..self.pos)
            .and_then(|b| str::from_utf8(b).ok())
            .unwrap_or_default();
        let n: i32 = s.parse().unwrap_or(0);
        Some(if neg { -n } else { n })
    }

    fn skip_semicolon(&mut self) {
        if self.peek() == Some(b';') {
            self.pos += 1;
        }
    }

    fn skip_comma(&mut self) {
        if self.peek() == Some(b',') {
            self.pos += 1;
        }
    }

    fn skip_to_eol(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'\r' || b == b'\n' {
                break;
            }
            self.pos += 1;
        }
        if self.peek() == Some(b'\r') {
            self.pos += 1;
        }
        if self.peek() == Some(b'\n') {
            self.pos += 1;
        }
    }

    /// Emit a `VectorSettings` event if settings changed and power, speed, and frequency are known.
    /// Only called when coordinates are actually being moved to (PU/PD with coords).
    fn flush_vector_settings(&mut self, events: &mut Vec<LaserEvent>) {
        if !self.settings_changed {
            return;
        }
        if let (Some(p), Some(s), Some(f)) = (self.vec_power, self.vec_speed, self.vec_freq) {
            events.push(LaserEvent::VectorSettings {
                power: p,
                speed: s,
                freq: f,
                air_assist: self.vec_air_assist,
            });
            self.settings_changed = false;
        }
    }

    fn run(&mut self) -> Result<Vec<LaserEvent>, ParseError> {
        let mut events = Vec::new();

        while self.pos < self.data.len() {
            // Stop at null padding (end-of-job trailer).
            if self.remaining().iter().all(|&b| b == 0) {
                break;
            }

            if self.mode == Mode::Hpgl && self.peek() != Some(0x1B) {
                self.parse_hpgl(&mut events)?;
                continue;
            }

            match self.peek() {
                Some(0x1B) => self.parse_esc(&mut events)?,
                Some(b'@') => {
                    if self.remaining().starts_with(b"@PJL ENTER LANGUAGE=PCL") {
                        self.skip_to_eol();
                        self.mode = Mode::Pcl;
                    } else {
                        self.skip_to_eol();
                    }
                }
                Some(_) => {
                    self.pos += 1; // skip non-ESC byte in PCL mode
                }
                None => break,
            }
        }

        Ok(events)
    }

    fn parse_esc(&mut self, events: &mut Vec<LaserEvent>) -> Result<(), ParseError> {
        self.pos += 1; // consume 0x1B

        // In HP-GL mode, Epilog Mini firmware (HPGLJobInterpreter::processJob) ONLY exits
        // on ESC E or ESC % 0 B. All other ESC sequences (including standard PCL5 ESC % 1 A)
        // are ignored and the parser stays in HP-GL mode.
        if self.mode == Mode::Hpgl {
            match self.peek() {
                Some(b'E') => {
                    self.pos += 1;
                    self.mode = Mode::Pcl;
                }
                Some(b'%') => {
                    self.pos += 1;
                    if self.remaining().starts_with(b"0B") {
                        self.pos += 2;
                        self.mode = Mode::Pcl;
                        // Returning to PCL restores front-panel raster air assist default.
                        self.raster.air_assist = None;
                    } else if self.remaining().len() >= 2 {
                        // Firmware consumes 2 bytes after ESC % and stays in HP-GL if not "0B".
                        self.pos += 2;
                    }
                }
                Some(_) => {
                    self.pos += 1;
                }
                None => {}
            }
            return Ok(());
        }

        match self.peek() {
            Some(b'%') => {
                self.pos += 1;
                if self.remaining().starts_with(b"-12345X") {
                    self.pos += 7; // UEL
                    if self.remaining().starts_with(b"@PJL JOB NAME=") {
                        self.pos += 14;
                        let len = self
                            .remaining()
                            .iter()
                            .take_while(|&&b| b != b'\r' && b != b'\n')
                            .count();
                        let title = self
                            .data
                            .get(self.pos..self.pos + len)
                            .map_or_else(String::new, |b| String::from_utf8_lossy(b).into_owned());
                        self.pos += len;
                        self.skip_to_eol();
                        self.seen_job_start = true;
                        events.push(LaserEvent::JobStart { title });
                    } else if self.remaining().starts_with(b"@PJL EOJ") {
                        self.pos += 8;
                        self.skip_to_eol();
                        if self.seen_job_start {
                            if self.job_dpi == 0 {
                                return Err(self.err("job missing non-zero PCL DPI (*t#R)"));
                            }
                            if self.job_raster_speed == 0 {
                                return Err(
                                    self.err("job missing non-zero PCL raster speed (&z#S)")
                                );
                            }
                            let trailer = self.remaining();
                            if trailer.len() < 8
                                || (!trailer.starts_with(b"&NPg&\r\n\0")
                                    && !trailer.get(..8).is_some_and(|t| t.iter().all(|&b| b == 0)))
                            {
                                return Err(self.err("missing post-EOJ trailer"));
                            }
                        }
                        events.push(LaserEvent::JobEnd);
                    }
                } else if self.remaining().starts_with(b"1B") {
                    self.pos += 2;
                    self.mode = Mode::Hpgl;
                    // Entering HP-GL resets air assist to front-panel vector default.
                    self.vec_air_assist = None;
                } else {
                    // Unknown % sequence — skip to next ESC or end-of-line.
                    while let Some(b) = self.peek() {
                        if b == 0x1B || b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                }
            }
            Some(b'E') => {
                self.pos += 1;
                self.mode = Mode::Pcl;
                // ESC E is a printer reset; @PJL ... literal follows.
            }
            Some(b'&' | b'*') => {
                let paramchar = self.consume().unwrap();
                let group = match self.consume() {
                    Some(b) => b as char,
                    None => return Err(self.err("unexpected EOF after ESC paramchar")),
                };
                self.parse_pcl_sequence(paramchar, group, events)?;
            }
            Some(_) => {
                self.pos += 1; // unknown ESC byte, skip
            }
            None => {}
        }
        Ok(())
    }

    /// Parse one PCL parameterized sequence (possibly combined via lowercase terminators).
    fn parse_pcl_sequence(
        &mut self,
        paramchar: u8,
        group: char,
        events: &mut Vec<LaserEvent>,
    ) -> Result<(), ParseError> {
        loop {
            // Special case: \x1B*b7MLT is Epilog's 3D raster marker.
            // After consuming \x1B, *, b, pos now points to "7MLT...".
            if paramchar == b'*' && group == 'b' && self.remaining().starts_with(b"7MLT") {
                self.pos += 4; // consume "7MLT"
                self.raster.mode = RasterMode::Greyscale3D;
                break; // M is an uppercase terminator
            }

            let value = self.read_integer().unwrap_or(0);
            let Some(term) = self.consume() else {
                return Err(self.err("unexpected EOF reading PCL terminator"));
            };
            let term_upper = term.to_ascii_uppercase();

            self.dispatch_pcl_cmd(paramchar, group, value, term_upper, events)?;

            if term.is_ascii_uppercase() {
                break; // uppercase = final terminator, combined sequence ends
            }
        }
        Ok(())
    }

    fn dispatch_pcl_cmd(
        &mut self,
        paramchar: u8,
        group: char,
        value: i32,
        term: u8, // always uppercase
        events: &mut Vec<LaserEvent>,
    ) -> Result<(), ParseError> {
        match (paramchar, group, term) {
            // &y group
            (b'&', 'y', b'P') => {
                if !(0..=100).contains(&value) {
                    return Err(self.err(format!("invalid PCL raster power: {value}")));
                }
                self.raster.power = value as u8;
            }
            (b'&', 'y', b'A') => {
                // Firmware only treats &y#A as a boolean autofocus enable (0 = no-op).
                if value != 0 {
                    events.push(LaserEvent::Autofocus);
                }
            }
            (b'&', 'y', b'O') => {
                // Firmware only sets bottom_up = 1 when non-zero; 0 is a no-op.
                if value != 0 {
                    self.raster.bottom_up = true;
                }
            }
            // &z group
            (b'&', 'z', b'S') => {
                if !(1..=100).contains(&value) {
                    return Err(self.err(format!("invalid PCL raster speed: {value}")));
                }
                self.raster.speed = value as u8;
                self.job_raster_speed = value as u8;
            }
            (b'&', 'z', b'A') => match value {
                0 => self.raster.air_assist = Some(false),
                1 => self.raster.air_assist = Some(true),
                2 => self.raster.air_assist = None,
                _ => return Err(self.err(format!("invalid PCL air assist: {value}"))),
            },
            // *t group
            (b'*', 't', b'R') => {
                if !matches!(value, 75 | 150 | 200 | 300 | 400 | 600 | 800 | 1200) {
                    return Err(self.err(format!("unsupported PCL DPI: {value}")));
                }
                self.raster.dpi = value as u32;
                self.job_dpi = value as u32;
            }
            // *r group
            (b'*', 'r', b'S') => self.raster.width = value as u32,
            (b'*', 'r', b'T') => self.raster.height = value as u32,
            (b'*', 'r', b'A') => {
                self.in_raster = true;
                events.push(LaserEvent::BeginRaster {
                    power: self.raster.power,
                    speed: self.raster.speed,
                    width: self.raster.width,
                    height: self.raster.height,
                    dpi: self.raster.dpi,
                    bottom_up: self.raster.bottom_up,
                    mode: self.raster.mode.clone(),
                    air_assist: self.raster.air_assist,
                });
            }
            (b'*', 'r', b'C') => {
                self.in_raster = false;
                events.push(LaserEvent::EndRaster);
                // Preserve job-level latched flags (dpi, bottom_up, air_assist) across raster blocks.
                let dpi = self.raster.dpi;
                let bottom_up = self.raster.bottom_up;
                let air_assist = self.raster.air_assist;
                self.raster = RasterAccum {
                    dpi,
                    bottom_up,
                    air_assist,
                    ..RasterAccum::default()
                };
            }
            // *b group
            (b'*', 'b', b'M') => {
                if value == 7 {
                    self.raster.mode = RasterMode::Greyscale3D;
                } else {
                    self.raster.mode = RasterMode::Bitmap;
                }
            }
            (b'*', 'b', b'A') => {
                self.row_width = Some(value);
            }
            (b'*', 'b', b'W') => {
                if !self.in_raster {
                    return Err(self.err("*b#W outside active raster block (*r1A..*rC)"));
                }
                let Some(row_width) = self.row_width else {
                    return Err(self.err("*b#W missing preceding row width (*b#A)"));
                };
                if value < 0 || value % 4 != 0 {
                    return Err(
                        self.err(format!("*b{value}W: raster payload must be 4-byte aligned"))
                    );
                }
                let n = value as usize;
                let Some(raw) = self.data.get(self.pos..self.pos + n) else {
                    return Err(self.err(format!(
                        "*b{n}W: only {} bytes remain",
                        self.data.len() - self.pos
                    )));
                };
                let decoded = packbits::decode(raw);
                self.pos += n;
                let rtl = row_width < 0;
                events.push(LaserEvent::RasterRow {
                    x: self.row_x,
                    y: self.row_y,
                    rtl,
                    data: decoded,
                });
                self.row_width = None;
            }
            // *p group
            (b'*', 'p', b'X') => self.row_x = value as u32,
            (b'*', 'p', b'Y') => self.row_y = value as u32,
            // No-op / unhandled sequences (&y0C, &y0Z, &u#D, &l#U, &l#Z, *r0F, etc.)
            _ => {}
        }
        Ok(())
    }

    fn parse_hpgl(&mut self, events: &mut Vec<LaserEvent>) -> Result<(), ParseError> {
        // Skip whitespace and bare semicolons between commands.
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n' | b';')) {
            self.pos += 1;
        }
        if matches!(self.peek(), None | Some(0x1B)) {
            return Ok(());
        }

        // Handle pen-down coordinate continuation: `,x,y` written by line_to after first PD.
        if self.peek() == Some(b',') && self.pen_down {
            self.pos += 1; // consume ','
            loop {
                let x = self.read_integer().unwrap_or(0);
                self.skip_comma();
                let y = self.read_integer().unwrap_or(0);
                events.push(LaserEvent::LineTo { x, y });
                if self.peek() != Some(b',') {
                    break;
                }
                self.pos += 1;
            }
            return Ok(());
        }

        let c1 = match self.consume() {
            Some(b) if b.is_ascii_alphabetic() => b.to_ascii_uppercase(),
            Some(b) => {
                return Err(self.err(format!("HPGL: unexpected byte 0x{b:02x}")));
            }
            None => return Ok(()),
        };
        let c2 = match self.consume() {
            Some(b) if b.is_ascii_alphabetic() => b.to_ascii_uppercase(),
            Some(b) => {
                return Err(self.err(format!(
                    "HPGL: expected second command letter, got 0x{b:02x}"
                )));
            }
            None => return Ok(()),
        };

        match (c1, c2) {
            (b'I', b'N') => {
                // Initialize: reset vector settings; firmware defaults frequency to 2500 Hz.
                self.vec_power = None;
                self.vec_speed = None;
                self.vec_freq = Some(2500);
                self.vec_air_assist = None;
                self.settings_changed = false;
                self.pen_down = false;
                self.skip_semicolon();
            }
            (b'X', b'R') => {
                let freq = self.read_integer().unwrap_or(0);
                if !(10..=5000).contains(&freq) {
                    return Err(self.err(format!("invalid HPGL frequency: {freq}")));
                }
                self.vec_freq = Some(freq as u16);
                self.settings_changed = true;
                self.skip_semicolon();
            }
            (b'Y', b'P') => {
                let power = self.read_integer().unwrap_or(0);
                if !(0..=100).contains(&power) {
                    return Err(self.err(format!("invalid HPGL power: {power}")));
                }
                self.vec_power = Some(power as u8);
                self.settings_changed = true;
                self.skip_semicolon();
            }
            (b'Z', b'S') => {
                let speed = self.read_integer().unwrap_or(0);
                if !(1..=100).contains(&speed) {
                    return Err(self.err(format!("invalid HPGL speed: {speed}")));
                }
                self.vec_speed = Some(speed as u8);
                self.settings_changed = true;
                self.skip_semicolon();
            }
            (b'W', b'A') => {
                match self.read_integer().unwrap_or(0) {
                    0 => {
                        self.vec_air_assist = Some(false);
                        self.settings_changed = true;
                    }
                    1 => {
                        self.vec_air_assist = Some(true);
                        self.settings_changed = true;
                    }
                    2 => {
                        self.vec_air_assist = None;
                        self.settings_changed = true;
                    }
                    v => return Err(self.err(format!("invalid HPGL air assist: {v}"))),
                }
                self.skip_semicolon();
            }
            (b'P', b'U') => {
                self.pen_down = false;
                let mut first = true;
                loop {
                    match self.read_integer() {
                        None => break,
                        Some(x) => {
                            if first {
                                self.flush_vector_settings(events);
                                first = false;
                            }
                            self.skip_comma();
                            let y = self.read_integer().unwrap_or(0);
                            events.push(LaserEvent::MoveTo { x, y });
                            if self.peek() != Some(b',') {
                                break;
                            }
                            self.pos += 1;
                        }
                    }
                }
                self.skip_semicolon();
            }
            (b'P', b'D') => {
                self.pen_down = true;
                let mut first = true;
                loop {
                    match self.read_integer() {
                        None => break,
                        Some(x) => {
                            if first {
                                self.flush_vector_settings(events);
                                first = false;
                            }
                            self.skip_comma();
                            let y = self.read_integer().unwrap_or(0);
                            events.push(LaserEvent::LineTo { x, y });
                            if self.peek() != Some(b',') {
                                break;
                            }
                            self.pos += 1;
                        }
                    }
                }
                self.skip_semicolon();
            }
            (b'P', b'M') => {
                let n = self.read_integer().unwrap_or(0);
                if n == 0 {
                    events.push(LaserEvent::BeginPolygonMode);
                }
                // PM1 (close subpath) and PM2 (exit polygon mode) are tracking state in the
                // firmware but don't produce distinct simulator events.
                self.skip_semicolon();
            }
            (b'F', b'P') => {
                events.push(LaserEvent::FillPolygon);
                self.skip_semicolon();
            }
            _ => {
                // Unknown HPGL command — skip to `;` or ESC.
                while let Some(b) = self.peek() {
                    if b == b';' || b == 0x1B {
                        break;
                    }
                    self.pos += 1;
                }
                self.skip_semicolon();
            }
        }
        Ok(())
    }
}

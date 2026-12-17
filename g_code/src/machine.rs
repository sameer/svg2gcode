use g_code::{
    command,
    emit::{Token, Value},
    parse::{ast::Snippet, snippet_parser},
};
use rust_decimal::{Decimal, prelude::ToPrimitive};

use crate::config::SupportedFunctionality;

/// Whether the tool is active (i.e. cutting)
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Tool {
    Off,
    On,
}

/// The distance mode for movement commands
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Distance {
    Absolute,
    Relative,
}

#[derive(Copy, Clone, Default, Debug)]
struct SnippetEffects {
    affects_xy: bool,
    distance_mode: Option<Distance>,
}

impl SnippetEffects {
    fn from_snippet(snippet: &Snippet<'_>) -> Self {
        let mut effects = Self::default();
        for token in snippet.iter_emit_tokens() {
            if let Token::Field(field) = token {
                if field.letters.eq_ignore_ascii_case("X")
                    || field.letters.eq_ignore_ascii_case("Y")
                    || field.letters.eq_ignore_ascii_case("I")
                    || field.letters.eq_ignore_ascii_case("J")
                {
                    effects.affects_xy = true;
                } else if field.letters.eq_ignore_ascii_case("G") {
                    match &field.value {
                        Value::Integer(90) => {
                            effects.distance_mode = Some(Distance::Absolute);
                        }
                        Value::Rational(d) if *d == Decimal::from(90) => {
                            effects.distance_mode = Some(Distance::Absolute);
                        }
                        Value::Integer(91) => {
                            effects.distance_mode = Some(Distance::Relative);
                        }
                        Value::Rational(d) if *d == Decimal::from(91) => {
                            effects.distance_mode = Some(Distance::Relative);
                        }
                        value => {
                            let g_major = match value {
                                Value::Integer(i) => Some(*i),
                                Value::Rational(d) => d.trunc().to_usize(),
                                Value::Float(_) | Value::String(_) => None,
                            };
                            if matches!(g_major, Some(20 | 28 | 30 | 53..=59 | 92)) {
                                effects.affects_xy = true;
                            }
                        }
                    }
                }
            }
        }
        effects
    }
}

/// Generic machine state simulation, assuming nothing is known about the machine when initialized.
/// This is used to reduce output G-Code verbosity and run repetitive actions.
#[derive(Debug, Clone)]
pub struct Machine<'input> {
    supported_functionality: SupportedFunctionality,
    tool_state: Option<Tool>,
    distance_mode: Option<Distance>,
    position: Option<(Decimal, Decimal)>,
    tool_on_sequence: Snippet<'input>,
    tool_on_effects: SnippetEffects,
    tool_off_sequence: Snippet<'input>,
    tool_off_effects: SnippetEffects,
    program_begin_sequence: Snippet<'input>,
    program_begin_effects: SnippetEffects,
    program_end_sequence: Snippet<'input>,
    /// Empty snippet used to provide the same iterator type when a sequence must be empty
    empty_snippet: Snippet<'input>,
}

impl<'input> Machine<'input> {
    pub fn new(
        supported_functionality: SupportedFunctionality,
        tool_on_sequence: Option<Snippet<'input>>,
        tool_off_sequence: Option<Snippet<'input>>,
        program_begin_sequence: Option<Snippet<'input>>,
        program_end_sequence: Option<Snippet<'input>>,
    ) -> Self {
        let empty_snippet = snippet_parser("").expect("empty string is a valid snippet");
        let tool_on_sequence = tool_on_sequence.unwrap_or_else(|| empty_snippet.clone());
        let tool_off_sequence = tool_off_sequence.unwrap_or_else(|| empty_snippet.clone());
        let program_begin_sequence =
            program_begin_sequence.unwrap_or_else(|| empty_snippet.clone());
        let program_end_sequence = program_end_sequence.unwrap_or_else(|| empty_snippet.clone());
        let tool_on_effects = SnippetEffects::from_snippet(&tool_on_sequence);
        let tool_off_effects = SnippetEffects::from_snippet(&tool_off_sequence);
        let program_begin_effects = SnippetEffects::from_snippet(&program_begin_sequence);
        Self {
            supported_functionality,
            tool_on_sequence,
            tool_on_effects,
            tool_off_sequence,
            tool_off_effects,
            program_begin_sequence,
            program_begin_effects,
            program_end_sequence,
            empty_snippet,
            tool_state: None,
            distance_mode: None,
            position: None,
        }
    }

    pub fn supported_functionality(&self) -> &SupportedFunctionality {
        &self.supported_functionality
    }

    /// Output gcode to turn the tool on.
    pub fn tool_on(&mut self) -> impl Iterator<Item = Token<'input>> + '_ {
        if self.tool_state == Some(Tool::Off) || self.tool_state.is_none() {
            self.tool_state = Some(Tool::On);
            if self.tool_on_effects.affects_xy {
                self.position = None;
            }
            if let Some(mode) = self.tool_on_effects.distance_mode {
                self.distance_mode = Some(mode);
            }
            self.tool_on_sequence.iter_emit_tokens()
        } else {
            self.empty_snippet.iter_emit_tokens()
        }
    }

    /// Output gcode to turn the tool off.
    pub fn tool_off(&mut self) -> impl Iterator<Item = Token<'input>> + '_ {
        if self.tool_state == Some(Tool::On) || self.tool_state.is_none() {
            self.tool_state = Some(Tool::Off);
            if self.tool_off_effects.affects_xy {
                self.position = None;
            }
            if let Some(mode) = self.tool_off_effects.distance_mode {
                self.distance_mode = Some(mode);
            }
            self.tool_off_sequence.iter_emit_tokens()
        } else {
            self.empty_snippet.iter_emit_tokens()
        }
    }

    /// Output user-defined setup gcode
    pub fn program_begin(&self) -> impl Iterator<Item = Token<'input>> + '_ {
        self.program_begin_sequence.iter_emit_tokens()
    }

    pub(crate) fn apply_program_begin_effects(&mut self) {
        self.position = None;
        if let Some(mode) = self.program_begin_effects.distance_mode {
            self.distance_mode = Some(mode);
        }
    }

    /// Output user-defined teardown gcode
    pub fn program_end(&self) -> impl Iterator<Item = Token<'input>> + '_ {
        self.program_end_sequence.iter_emit_tokens()
    }

    /// Output absolute distance field if mode was relative or unknown.
    pub fn absolute(&mut self) -> Option<impl DoubleEndedIterator<Item = Token<'input>>> {
        if self.distance_mode == Some(Distance::Relative) || self.distance_mode.is_none() {
            self.distance_mode = Some(Distance::Absolute);
            Some(command!(AbsoluteDistanceMode {}).into_token_iter())
        } else {
            None
        }
    }

    /// Output relative distance field if mode was absolute or unknown.
    pub fn relative(&mut self) -> Option<impl DoubleEndedIterator<Item = Token<'input>>> {
        if self.distance_mode == Some(Distance::Absolute) || self.distance_mode.is_none() {
            self.distance_mode = Some(Distance::Relative);
            self.position = None;
            Some(command!(RelativeDistanceMode {}).into_token_iter())
        } else {
            None
        }
    }

    /// Updates the simulated X/Y position for an absolute move to `(x, y)`.
    ///
    /// Returns `false` if the machine is already known to be at `(x, y)` in
    /// [`Distance::Absolute`] mode, meaning a move to `(x, y)` is redundant.
    pub(crate) fn move_to(&mut self, x: Decimal, y: Decimal) -> bool {
        if self.distance_mode != Some(Distance::Absolute) {
            self.position = None;
            return true;
        }
        if self.position == Some((x, y)) {
            false
        } else {
            self.position = Some((x, y));
            true
        }
    }
}

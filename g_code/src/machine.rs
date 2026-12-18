use g_code::{
    command,
    emit::Token,
    parse::{ast::Snippet, snippet_parser},
};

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

/// Generic machine state simulation, assuming nothing is known about the machine when initialized.
/// This is used to reduce output G-Code verbosity and run repetitive actions.
#[derive(Debug, Clone)]
pub struct Machine<'input> {
    supported_functionality: SupportedFunctionality,
    tool_state: Option<Tool>,
    distance_mode: Option<Distance>,
    tool_on_sequence: Snippet<'input>,
    tool_off_sequence: Snippet<'input>,
    program_begin_sequence: Snippet<'input>,
    program_end_sequence: Snippet<'input>,
    /// Empty snippet used to provide the same iterator type when a sequence must be empty
    empty_snippet: Snippet<'input>,
}

impl Default for Machine<'_> {
    fn default() -> Self {
        Self::new(SupportedFunctionality::default(), None, None, None, None)
    }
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
        Self {
            supported_functionality,
            tool_on_sequence: tool_on_sequence.unwrap_or_else(|| empty_snippet.clone()),
            tool_off_sequence: tool_off_sequence.unwrap_or_else(|| empty_snippet.clone()),
            program_begin_sequence: program_begin_sequence.unwrap_or_else(|| empty_snippet.clone()),
            program_end_sequence: program_end_sequence.unwrap_or_else(|| empty_snippet.clone()),
            empty_snippet,
            tool_state: None,
            distance_mode: None,
        }
    }

    pub fn supported_functionality(&self) -> &SupportedFunctionality {
        &self.supported_functionality
    }

    /// Output gcode to turn the tool on.
    pub fn tool_on(&mut self) -> impl Iterator<Item = Token<'input>> + '_ {
        if self.tool_state == Some(Tool::Off) || self.tool_state.is_none() {
            self.tool_state = Some(Tool::On);
            self.tool_on_sequence.iter_emit_tokens()
        } else {
            self.empty_snippet.iter_emit_tokens()
        }
    }

    /// Output gcode to turn the tool off.
    pub fn tool_off(&mut self) -> impl Iterator<Item = Token<'input>> + '_ {
        if self.tool_state == Some(Tool::On) || self.tool_state.is_none() {
            self.tool_state = Some(Tool::Off);
            self.tool_off_sequence.iter_emit_tokens()
        } else {
            self.empty_snippet.iter_emit_tokens()
        }
    }

    /// Output user-defined setup gcode
    pub fn program_begin(&self) -> impl Iterator<Item = Token<'input>> + '_ {
        self.program_begin_sequence.iter_emit_tokens()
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
            Some(command!(RelativeDistanceMode {}).into_token_iter())
        } else {
            None
        }
    }
}

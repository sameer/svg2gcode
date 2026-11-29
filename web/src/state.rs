use std::{convert::TryInto, num::ParseFloatError};

use serde::{Deserialize, Serialize};
use svg2gcode::config::{
    BedCheck, ConversionConfig, MachineConfig, PostprocessConfig, Settings, SupportedFunctionality,
    Version,
};
use svgtypes::Length;
use thiserror::Error;
use yewdux::store::Store;

#[derive(Debug, Clone, PartialEq, Store)]
#[store]
pub struct FormState {
    pub tolerance: Result<f64, ParseFloatError>,
    pub feedrate: Result<f64, ParseFloatError>,
    pub origin: [Option<Result<f64, ParseFloatError>>; 2],
    pub circular_interpolation: bool,
    pub optimize_path_order: bool,
    pub dpi: Result<f64, ParseFloatError>,
    pub tool_on_sequence: Option<Result<String, String>>,
    pub tool_off_sequence: Option<Result<String, String>>,
    pub begin_sequence: Option<Result<String, String>>,
    pub end_sequence: Option<Result<String, String>>,
    pub checksums: bool,
    pub line_numbers: bool,
    pub newline_before_comment: bool,
    pub starting_point: [Option<Result<f64, ParseFloatError>>; 2],
    pub fit_to_area: [Option<Result<f64, ParseFloatError>>; 2],
    pub fit_shrink_only: bool,
    pub fill_as_outline: bool,
    pub selector_filter: Option<Result<String, String>>,
    pub min_shape_size: Option<Result<f64, ParseFloatError>>,
    pub simplify: Option<Result<f64, ParseFloatError>>,
    pub bed_size: [Option<Result<f64, ParseFloatError>>; 2],
    pub bed_check_warn_only: bool,
}

impl Default for FormState {
    fn default() -> Self {
        let app_state = AppState::default();
        Self::from(&app_state.settings)
    }
}

#[derive(Debug, Error)]
pub enum FormStateConversionError {
    #[error(transparent)]
    Float(#[from] ParseFloatError),
    #[error("could not parse gcode: {0}")]
    GCode(String),
    #[error("{0}")]
    Selector(String),
}

impl TryInto<Settings> for &FormState {
    type Error = FormStateConversionError;

    fn try_into(self) -> Result<Settings, Self::Error> {
        Ok(Settings {
            conversion: svg2gcode::config::GCodeConfig {
                inner: ConversionConfig {
                    dpi: self.dpi.clone()?,
                    origin: [
                        self.origin[0].clone().transpose()?,
                        self.origin[1].clone().transpose()?,
                    ],
                    extra_attribute_name: None,
                    optimize_path_order: self.optimize_path_order,
                    selector_filter: self
                        .selector_filter
                        .clone()
                        .transpose()
                        .map_err(FormStateConversionError::Selector)?,
                    starting_point: [
                        self.starting_point[0].clone().transpose()?,
                        self.starting_point[1].clone().transpose()?,
                    ],
                    fit_to_area: [
                        self.fit_to_area[0].clone().transpose()?,
                        self.fit_to_area[1].clone().transpose()?,
                    ],
                    fit_shrink_only: self.fit_shrink_only,
                    fill_as_outline: self.fill_as_outline,
                    min_shape_size: self.min_shape_size.clone().transpose()?,
                    simplify: self.simplify.clone().transpose()?,
                },
                tolerance: self.tolerance.clone()?,
                feedrate: self.feedrate.clone()?,
            },
            machine: MachineConfig {
                supported_functionality: SupportedFunctionality {
                    circular_interpolation: self.circular_interpolation,
                },
                tool_on_sequence: self
                    .tool_on_sequence
                    .clone()
                    .transpose()
                    .map_err(FormStateConversionError::GCode)?,
                tool_off_sequence: self
                    .tool_off_sequence
                    .clone()
                    .transpose()
                    .map_err(FormStateConversionError::GCode)?,
                begin_sequence: self
                    .begin_sequence
                    .clone()
                    .transpose()
                    .map_err(FormStateConversionError::GCode)?,
                end_sequence: self
                    .end_sequence
                    .clone()
                    .transpose()
                    .map_err(FormStateConversionError::GCode)?,
                bed_size: [
                    self.bed_size[0].clone().transpose()?,
                    self.bed_size[1].clone().transpose()?,
                ],
                bed_check: if self.bed_check_warn_only {
                    BedCheck::Warn
                } else {
                    BedCheck::Error
                },
            },
            postprocess: PostprocessConfig {
                checksums: self.checksums,
                line_numbers: self.line_numbers,
                newline_before_comment: self.newline_before_comment,
            },
            version: Version::latest(),
        })
    }
}

impl From<&Settings> for FormState {
    fn from(settings: &Settings) -> Self {
        Self {
            tolerance: Ok(settings.conversion.tolerance),
            feedrate: Ok(settings.conversion.feedrate),
            circular_interpolation: settings
                .machine
                .supported_functionality
                .circular_interpolation,
            optimize_path_order: settings.conversion.inner.optimize_path_order,
            origin: [
                settings.conversion.inner.origin[0].map(Ok),
                settings.conversion.inner.origin[1].map(Ok),
            ],
            dpi: Ok(settings.conversion.inner.dpi),
            tool_on_sequence: settings.machine.tool_on_sequence.clone().map(Ok),
            tool_off_sequence: settings.machine.tool_off_sequence.clone().map(Ok),
            begin_sequence: settings.machine.begin_sequence.clone().map(Ok),
            end_sequence: settings.machine.end_sequence.clone().map(Ok),
            checksums: settings.postprocess.checksums,
            line_numbers: settings.postprocess.line_numbers,
            newline_before_comment: settings.postprocess.newline_before_comment,
            starting_point: [
                settings.conversion.inner.starting_point[0].map(Ok),
                settings.conversion.inner.starting_point[1].map(Ok),
            ],
            fit_to_area: [
                settings.conversion.inner.fit_to_area[0].map(Ok),
                settings.conversion.inner.fit_to_area[1].map(Ok),
            ],
            fit_shrink_only: settings.conversion.inner.fit_shrink_only,
            fill_as_outline: settings.conversion.inner.fill_as_outline,
            selector_filter: settings.conversion.inner.selector_filter.clone().map(Ok),
            min_shape_size: settings.conversion.inner.min_shape_size.map(Ok),
            simplify: settings.conversion.inner.simplify.map(Ok),
            bed_size: [
                settings.machine.bed_size[0].map(Ok),
                settings.machine.bed_size[1].map(Ok),
            ],
            bed_check_warn_only: settings.machine.bed_check == BedCheck::Warn,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Store)]
#[store(storage = "local", storage_tab_sync)]
pub struct AppState {
    pub first_visit: bool,
    pub settings: Settings,
    #[serde(skip)]
    pub svgs: Vec<Svg>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Svg {
    pub content: String,
    pub filename: String,
    pub dimensions: [Option<Length>; 2],
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            first_visit: true,
            settings: Settings::default(),
            svgs: vec![],
        }
    }
}

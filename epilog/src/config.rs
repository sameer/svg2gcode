//! Configuration types and validation for Epilog PCL job generation.

use serde::{Deserialize, Serialize};
use svg2star::lower::ConversionConfig;

/// Valid Epilog laser power percentages.
const POWER_RANGE: std::ops::RangeInclusive<u8> = 0..=100;
/// Valid Epilog laser speed percentages.
const SPEED_RANGE: std::ops::RangeInclusive<u8> = 0..=100;
/// Valid Epilog Legend vector pulse frequencies in Hz.
const FREQ_RANGE: std::ops::RangeInclusive<u16> = 10..=5000;
/// Discrete resolutions accepted by the Epilog Legend Mini firmware (`*t#R`).
const SUPPORTED_DPIS: [u32; 8] = [75, 150, 200, 300, 400, 600, 800, 1200];

/// Laser parameters for a single raster engraving layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RasterConfig {
    /// [ConversionConfig::selector_filter].
    pub selector_filter: Option<String>,
    /// Laser power (0-100 %).
    pub power: u8,
    /// Laser speed (0-100 %).
    pub speed: u8,
    /// Per-layer air assist override (`None` falls back to [`EpilogConfig::raster_air_assist`]).
    pub air_assist: Option<bool>,
}

impl Default for RasterConfig {
    fn default() -> Self {
        Self {
            selector_filter: None,
            power: 0,
            speed: 100,
            air_assist: None,
        }
    }
}

impl RasterConfig {
    fn validate(&self, layer_idx: usize) -> Result<(), String> {
        if !POWER_RANGE.contains(&self.power) {
            return Err(format!(
                "Power {} is not valid for raster layer {layer_idx}",
                self.power
            ));
        }
        if !SPEED_RANGE.contains(&self.speed) {
            return Err(format!(
                "Speed {} is out of range for raster layer {layer_idx}",
                self.speed
            ));
        }
        Ok(())
    }
}

/// Laser parameters for a single vector pass (e.g. mark, score, or cut).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VectorConfig {
    /// [ConversionConfig::selector_filter].
    pub selector_filter: Option<String>,
    /// Laser power (0-100 %).
    pub power: u8,
    /// Laser speed (0-100 %).
    pub speed: u8,
    /// Pulse frequency in Hz (10-5000).
    pub frequency: u16,
    /// Per-layer air assist override (`None` falls back to [`EpilogConfig::vector_air_assist`]).
    pub air_assist: Option<bool>,
}

impl Default for VectorConfig {
    fn default() -> Self {
        Self {
            selector_filter: None,
            power: 0,
            speed: 100,
            frequency: 5000,
            air_assist: None,
        }
    }
}

impl VectorConfig {
    fn validate(&self, layer_idx: usize) -> Result<(), String> {
        if !POWER_RANGE.contains(&self.power) {
            return Err(format!(
                "Power {} is not valid for vector layer {layer_idx}",
                self.power
            ));
        }
        if !SPEED_RANGE.contains(&self.speed) {
            return Err(format!(
                "Speed {} is out of range for vector layer {layer_idx}",
                self.speed
            ));
        }
        if !FREQ_RANGE.contains(&self.frequency) {
            return Err(format!("Frequency {} is out of range", self.frequency));
        }
        Ok(())
    }
}

/// Configuration for PCL output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpilogConfig {
    /// Generic SVG conversion settings (DPI, origin, path optimization, etc.)
    pub inner: ConversionConfig,
    /// Job title sent to the machine.
    pub title: String,
    /// Whether autofocus should be enabled (true/false).
    pub autofocus: bool,
    /// Device resolution in dots per inch (75, 150, 200, 300, 400, 600, 800, or 1200).
    pub dpi: u32,
    /// Curve flattening tolerance in millimeters.
    pub tolerance: f64,
    /// Ordered raster engraving layers.
    pub rasters: Vec<RasterConfig>,
    /// Engrave raster rows from bottom to top (`&y1O`), pulling smoke toward rear exhaust.
    ///
    /// Firmware-global because `&y1O` is a one-way latch for the job.
    pub raster_bottom_up: bool,
    /// Default air assist override for raster passes [`None`] uses the machine setting.
    pub raster_air_assist: Option<bool>,
    /// Ordered vector passes (mark, score, cut, etc.).
    pub vectors: Vec<VectorConfig>,
    /// Default air assist override for vector passes [`None`] uses the machine setting.
    pub vector_air_assist: Option<bool>,
}

impl Default for EpilogConfig {
    fn default() -> Self {
        Self {
            inner: ConversionConfig::default(),
            title: String::new(),
            autofocus: true,
            dpi: 600,
            tolerance: 0.002,
            rasters: vec![RasterConfig::default()],
            raster_bottom_up: false,
            raster_air_assist: None,
            vectors: vec![VectorConfig::default()],
            vector_air_assist: None,
        }
    }
}

impl EpilogConfig {
    /// Validate that all parameters are within Epilog Legend Mini firmware bounds.
    pub fn validate(&self) -> Result<(), String> {
        if !SUPPORTED_DPIS.contains(&self.dpi) {
            return Err(format!(
                "DPI {} is not supported (must be one of {SUPPORTED_DPIS:?})",
                self.dpi
            ));
        }
        for (idx, layer) in self.rasters.iter().enumerate() {
            layer.validate(idx)?;
        }
        for (idx, layer) in self.vectors.iter().enumerate() {
            layer.validate(idx)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::*;

    #[hegel::test]
    fn valid_config_validates_and_json_roundtrips(tc: TestCase) {
        let dpi = tc.draw(gs::sampled_from(&SUPPORTED_DPIS));
        let n_rasters = tc.draw(gs::integers::<usize>().min_value(0).max_value(4));
        let rasters = (0..n_rasters)
            .map(|_| RasterConfig {
                selector_filter: tc.draw(gs::booleans()).then(|| ".r".to_string()),
                power: tc.draw(gs::integers::<u8>().min_value(0).max_value(100)),
                speed: tc.draw(gs::integers::<u8>().min_value(0).max_value(100)),
                air_assist: tc
                    .draw(gs::booleans())
                    .then(|| tc.draw(gs::booleans())),
            })
            .collect();
        let n_vectors = tc.draw(gs::integers::<usize>().min_value(0).max_value(4));
        let vectors = (0..n_vectors)
            .map(|_| VectorConfig {
                selector_filter: tc.draw(gs::booleans()).then(|| ".v".to_string()),
                power: tc.draw(gs::integers::<u8>().min_value(0).max_value(100)),
                speed: tc.draw(gs::integers::<u8>().min_value(0).max_value(100)),
                frequency: tc.draw(gs::integers::<u16>().min_value(10).max_value(5000)),
                air_assist: tc
                    .draw(gs::booleans())
                    .then(|| tc.draw(gs::booleans())),
            })
            .collect();

        let config = EpilogConfig {
            title: "job".to_string(),
            autofocus: tc.draw(gs::booleans()),
            dpi,
            rasters,
            raster_bottom_up: tc.draw(gs::booleans()),
            raster_air_assist: tc
                .draw(gs::booleans())
                .then(|| tc.draw(gs::booleans())),
            vectors,
            vector_air_assist: tc
                .draw(gs::booleans())
                .then(|| tc.draw(gs::booleans())),
            ..Default::default()
        };

        assert!(config.validate().is_ok());
        let json = serde_json::to_string(&config).unwrap();
        let roundtripped: EpilogConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, roundtripped);
    }

    #[hegel::test]
    fn invalid_params_are_rejected(tc: TestCase) {
        let mut cfg = EpilogConfig::default();
        match tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) {
            0 => {
                let bad_dpi = tc.draw(gs::integers::<u32>());
                if SUPPORTED_DPIS.contains(&bad_dpi) {
                    return;
                }
                cfg.dpi = bad_dpi;
            }
            1 => {
                cfg.rasters.first_mut().unwrap().power =
                    tc.draw(gs::integers::<u8>().min_value(101).max_value(255));
            }
            2 => {
                cfg.rasters.first_mut().unwrap().speed =
                    tc.draw(gs::integers::<u8>().min_value(101).max_value(255));
            }
            3 => {
                cfg.vectors.first_mut().unwrap().power =
                    tc.draw(gs::integers::<u8>().min_value(101).max_value(255));
            }
            _ => {
                cfg.vectors.first_mut().unwrap().frequency = if tc.draw(gs::booleans()) {
                    tc.draw(gs::integers::<u16>().min_value(0).max_value(9))
                } else {
                    tc.draw(gs::integers::<u16>().min_value(5001).max_value(u16::MAX))
                };
            }
        }
        assert!(cfg.validate().is_err());
    }
}

//! Integration smoke test on `tests/smooth_curves.svg`.

use svg2epilog::{
    EpilogConfig, VectorConfig,
    simulator::{LaserEvent, Simulator},
    svg_to_epilog,
};
use svg2star::lower::{ConversionConfig, ConversionOptions};

const SMOOTH_CURVES_SVG: &str = include_str!("../../g_code/tests/smooth_curves.svg");

#[test]
fn smooth_curves_integration_smoke() {
    let doc = roxmltree::Document::parse(SMOOTH_CURVES_SVG).expect("parse smooth_curves.svg");
    let config = EpilogConfig {
        inner: ConversionConfig {
            origin: [Some(0.0), Some(0.0)],
            ..Default::default()
        },
        title: "smooth_curves.svg".to_string(),
        autofocus: true,
        dpi: 1200,
        tolerance: 0.002,
        vectors: vec![VectorConfig {
            power: 100,
            speed: 50,
            frequency: 5000,
            ..Default::default()
        }],
        ..Default::default()
    };

    let mut prn = Vec::new();
    svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut prn).expect("svg_to_epilog");

    assert!(
        prn.len() > 5000,
        "output unexpectedly small: {} bytes",
        prn.len()
    );
    assert!(prn.starts_with(b"\x1b%-12345X"));

    // At least 8 null bytes must trail `@PJL EOJ` for Epilog's LPDJobServer.
    let null_count = prn.iter().rev().take_while(|&&b| b == 0).count();
    assert!(
        null_count >= 8,
        "expected >= 8 trailing nulls, got {null_count}"
    );

    // End-of-job must exit HPGL via ESC E directly (not ESC%1A).
    let eoj_pos = prn
        .windows(b"@PJL EOJ".len())
        .position(|w| w == b"@PJL EOJ")
        .expect("EOJ marker missing");
    let tail = prn
        .get(eoj_pos.saturating_sub(20)..eoj_pos)
        .unwrap_or_default();
    assert!(!tail.windows(4).any(|w| w == b"\x1b%1A"));

    let events = Simulator::parse(&prn).expect("simulator parse failed");
    assert!(events.contains(&LaserEvent::Autofocus));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LaserEvent::RasterRow { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LaserEvent::LineTo { .. }))
    );
    assert!(events.contains(&LaserEvent::JobEnd));
}

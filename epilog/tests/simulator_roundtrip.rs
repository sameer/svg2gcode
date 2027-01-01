use hegel::{TestCase, generators as gs};
use svg2epilog::{
    EpilogConfig, EpilogDriver,
    simulator::{LaserEvent, RasterMode, Simulator},
    svg_to_epilog,
};
use svg2star::lower::{ConversionConfig, ConversionOptions};

const SUPPORTED_DPIS: [u32; 8] = [75, 150, 200, 300, 400, 600, 800, 1200];

fn draw_tristate(tc: &TestCase) -> Option<bool> {
    tc.draw(gs::booleans()).then(|| tc.draw(gs::booleans()))
}

// ---------------------------------------------------------------------------

#[hegel::test]
fn driver_vector_roundtrip(tc: TestCase) {
    let dpi = tc.draw(gs::sampled_from(&SUPPORTED_DPIS));
    let autofocus = tc.draw(gs::booleans());
    let power = tc.draw(gs::integers::<u8>().min_value(0).max_value(100));
    let speed = tc.draw(gs::integers::<u8>().min_value(1).max_value(100));
    let freq = tc.draw(gs::integers::<u16>().min_value(10).max_value(5000));
    let air_assist = draw_tristate(&tc);
    let title_bytes =
        tc.draw(gs::vecs(gs::integers::<u8>().min_value(0x00).max_value(0x7e)).max_size(32));
    let title: String = title_bytes.into_iter().map(char::from).collect();
    let expected_title: String = title.chars().filter(|c| !c.is_control()).collect();

    let n_cmds = tc.draw(gs::integers::<usize>().min_value(0).max_value(12));
    let mut cmds = Vec::with_capacity(n_cmds);
    for i in 0..n_cmds {
        let is_move = i == 0 || tc.draw(gs::booleans());
        let x = tc.draw(gs::integers::<i32>().min_value(0).max_value(20_000));
        let y = tc.draw(gs::integers::<i32>().min_value(0).max_value(10_000));
        cmds.push((is_move, x, y));
    }

    let mut driver = EpilogDriver::new(Vec::new(), dpi);
    driver.begin_job(&title, autofocus).unwrap();
    if !cmds.is_empty() {
        driver
            .set_vector_settings(power, speed, freq, air_assist)
            .unwrap();
        for &(is_move, x, y) in &cmds {
            if is_move {
                driver.move_to(x, y).unwrap();
            } else {
                driver.line_to(x, y).unwrap();
            }
        }
    }
    driver.end_job().unwrap();
    let data = driver.into_inner();

    let events = Simulator::parse(&data).expect("parse failed");
    assert!(matches!(
        events.first(),
        Some(LaserEvent::JobStart { title }) if *title == expected_title
    ));
    assert_eq!(events.contains(&LaserEvent::Autofocus), autofocus);
    assert!(events.contains(&LaserEvent::JobEnd));

    if !cmds.is_empty() {
        assert!(events.iter().any(|e| matches!(
            e,
            LaserEvent::VectorSettings {
                power: p,
                speed: s,
                freq: f,
                air_assist: a,
            } if *p == power && *s == speed && *f == freq && *a == air_assist
        )));
        let parsed_moves: Vec<(bool, i32, i32)> = events
            .iter()
            .filter_map(|e| match *e {
                LaserEvent::MoveTo { x, y } => Some((true, x, y)),
                LaserEvent::LineTo { x, y } => Some((false, x, y)),
                _ => None,
            })
            .collect();
        assert_eq!(parsed_moves, cmds);
    }
}

#[hegel::test]
fn driver_raster_roundtrip(tc: TestCase) {
    let dpi = tc.draw(gs::sampled_from(&SUPPORTED_DPIS));
    let is_3d = tc.draw(gs::booleans());
    let power = tc.draw(gs::integers::<u8>().min_value(0).max_value(100));
    let speed = tc.draw(gs::integers::<u8>().min_value(1).max_value(100));
    let bottom_up = tc.draw(gs::booleans());
    let air_assist = draw_tristate(&tc);
    let x_base = tc.draw(gs::integers::<u32>().min_value(0).max_value(28_800));

    let n_rows = tc.draw(gs::integers::<usize>().min_value(1).max_value(8));
    let row_len = tc.draw(gs::integers::<usize>().min_value(1).max_value(16));
    let mut rows = Vec::with_capacity(n_rows);
    for _ in 0..n_rows {
        let is_blank = tc.draw(gs::booleans());
        let row = if is_blank {
            vec![0u8; row_len]
        } else {
            tc.draw(
                gs::vecs(gs::integers::<u8>())
                    .min_size(row_len)
                    .max_size(row_len),
            )
        };
        rows.push(row);
    }

    let block_w = if is_3d {
        row_len as u32
    } else {
        (row_len * 8) as u32
    };
    let mut driver = EpilogDriver::new(Vec::new(), dpi);
    driver.begin_job("raster", false).unwrap();
    if is_3d {
        driver
            .begin_raster_3d(power, speed, block_w, n_rows as u32, bottom_up, air_assist)
            .unwrap();
    } else {
        driver
            .begin_raster(power, speed, block_w, n_rows as u32, bottom_up, air_assist)
            .unwrap();
    }

    let mut expected_rows = Vec::new();
    let mut ltr = true;
    for (y, row) in rows.iter().enumerate() {
        let y_u32 = y as u32;
        if is_3d {
            driver.write_raster_line_3d(x_base, y_u32, row).unwrap();
        } else {
            driver.write_raster_line(x_base, y_u32, row).unwrap();
        }
        if let (Some(first), Some(last)) = (
            row.iter().position(|&b| b != 0),
            row.iter().rposition(|&b| b != 0),
        ) {
            let trimmed = row.get(first..=last).unwrap();
            let x_expected = if is_3d {
                x_base + first as u32
            } else {
                x_base + first as u32 * 8
            };
            let data_expected: Vec<u8> = if ltr {
                trimmed.to_vec()
            } else if is_3d {
                trimmed.iter().copied().rev().collect()
            } else {
                trimmed
                    .iter()
                    .copied()
                    .map(u8::reverse_bits)
                    .rev()
                    .collect()
            };
            expected_rows.push((x_expected, y_u32, !ltr, data_expected));
            ltr = !ltr;
        }
    }
    driver.end_raster().unwrap();
    driver.end_job().unwrap();

    let events = Simulator::parse(&driver.into_inner()).expect("parse failed");
    let expected_mode = if is_3d {
        RasterMode::Greyscale3D
    } else {
        RasterMode::Bitmap
    };
    assert!(events.iter().any(|e| matches!(
        e,
        LaserEvent::BeginRaster {
            mode,
            dpi: d,
            power: p,
            speed: s,
            bottom_up: bu,
            air_assist: a,
            ..
        } if *mode == expected_mode
            && *d == dpi
            && *p == power
            && *s == speed
            && *bu == bottom_up
            && *a == air_assist
    )));

    let parsed_rows: Vec<(u32, u32, bool, Vec<u8>)> = events
        .iter()
        .filter_map(|e| match e {
            LaserEvent::RasterRow { x, y, rtl, data } => Some((*x, *y, *rtl, data.to_vec())),
            _ => None,
        })
        .collect();
    assert_eq!(parsed_rows, expected_rows);
}

#[test]
fn hpgl_exit_before_raster() {
    // The driver must write ESC%0B (Epilog Mini's actual HPGL exit escape) before any raster
    // commands. Epilog Mini firmware does NOT exit HPGL on ESC%1A or bare ESC bytes.
    let mut d = EpilogDriver::new(Vec::new(), 600);
    d.begin_job("mixed", false).unwrap();
    d.set_vector_settings(80, 50, 500, Some(true)).unwrap();
    d.move_to(0, 0).unwrap();
    d.line_to(100, 100).unwrap();
    d.begin_raster(70, 60, 8, 4, false, Some(false)).unwrap();
    d.write_raster_line(0, 0, &[0xFF]).unwrap();
    d.end_raster().unwrap();
    d.end_job().unwrap();
    let data = d.into_inner();

    // The real raster starts after we exit HP-GL mode.
    let pos_0b = data
        .windows(4)
        .position(|w| w == b"\x1b%0B")
        .expect("ESC%0B (exit HPGL) missing from output");
    let pos_real_raster = data
        .get(pos_0b..)
        .unwrap_or_default()
        .windows(5)
        .position(|w| w == b"\x1b*r1A")
        .map(|pos| pos_0b + pos)
        .expect("*r1A (real raster) missing from output");

    assert!(
        pos_0b < pos_real_raster,
        "ESC%0B (at {pos_0b}) must precede *r1A (at {pos_real_raster})"
    );

    // Simulator must parse cleanly and see both vector and raster events.
    let events = Simulator::parse(&data).expect("simulator parse failed");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LaserEvent::LineTo { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LaserEvent::RasterRow { .. }))
    );
}

#[test]
fn test_svg_roundtrip() {
    // Full pipeline: SVG with both a stroked rectangle (vector) and an embedded
    // PNG (raster).  Verifies the driver produces well-formed output for a mixed job.
    let svg_text = include_str!("mixed_raster_vector.svg");
    let doc = roxmltree::Document::parse(svg_text).unwrap();

    let dpi = 600u32;
    let config = EpilogConfig {
        inner: ConversionConfig {
            dpi: 96.0,
            origin: [Some(0.0), Some(0.0)],
            extra_attribute_name: None,
            optimize_path_order: false,
            selector_filter: None,
            starting_point: [None; 2],
            ..Default::default()
        },
        title: "test".to_string(),
        autofocus: false,
        tolerance: 25.4 / f64::from(dpi),
        dpi,
        rasters: vec![svg2epilog::RasterConfig {
            power: 70,
            speed: 60,
            ..Default::default()
        }],
        raster_bottom_up: false,
        raster_air_assist: None,
        vectors: vec![svg2epilog::VectorConfig {
            selector_filter: None,
            power: 80,
            speed: 50,
            frequency: 500,
            air_assist: None,
        }],
        vector_air_assist: None,
    };

    let mut data = vec![];
    svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data)
        .expect("SVG conversion produced an error");

    let events =
        Simulator::parse(&data).expect("simulator failed on mixed_raster_vector.svg output");

    // Must have job markers
    assert!(matches!(events.first(), Some(LaserEvent::JobStart { .. })));
    assert!(events.contains(&LaserEvent::JobEnd));

    // Must have vector moves (test.svg has paths)
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LaserEvent::LineTo { .. })),
        "no vector lines found"
    );

    // Must have raster rows (test.svg has an embedded image)
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LaserEvent::RasterRow { .. })),
        "no raster rows found"
    );

    // The driver uses 3D mode for embedded images
    assert!(events.iter().any(|e| matches!(
        e,
        LaserEvent::BeginRaster {
            mode: RasterMode::Greyscale3D,
            ..
        }
    )));
}

#[test]
fn svg_fill_rect_uses_raster_fill() {
    // Full SVG pipeline: filled rect → raster rows; stroked rect → HP-GL LineTo.
    let svg_text = include_str!("filled_rect.svg");
    let doc = roxmltree::Document::parse(svg_text).unwrap();

    let dpi = 600u32;
    let config = EpilogConfig {
        inner: ConversionConfig {
            dpi: 96.0,
            origin: [Some(0.0), Some(0.0)],
            extra_attribute_name: None,
            optimize_path_order: false,
            selector_filter: None,
            starting_point: [None; 2],
            ..Default::default()
        },
        title: "fill-test".to_string(),
        autofocus: false,
        tolerance: 25.4 / f64::from(dpi),
        dpi,
        rasters: vec![svg2epilog::RasterConfig {
            power: 0,
            speed: 100,
            ..Default::default()
        }],
        raster_bottom_up: false,
        raster_air_assist: None,
        vectors: vec![svg2epilog::VectorConfig {
            selector_filter: None,
            power: 80,
            speed: 50,
            frequency: 500,
            air_assist: None,
        }],
        vector_air_assist: None,
    };

    let mut data = vec![];
    svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data)
        .expect("SVG conversion produced an error");

    let events = Simulator::parse(&data).expect("simulator failed on filled_rect.svg output");

    // Filled rect must produce raster rows.
    let raster_row_count = events
        .iter()
        .filter(|e| matches!(e, LaserEvent::RasterRow { .. }))
        .count();
    assert!(
        raster_row_count >= 2,
        "expected raster rows from fill, got {raster_row_count}"
    );

    // Stroked rect must still produce HP-GL vector lines.
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LaserEvent::LineTo { .. })),
        "expected LineTo events from the stroked rectangle"
    );

    // Firmware-level polygon fill commands must NOT appear (they are firmware stubs).
    assert!(
        !events.contains(&LaserEvent::BeginPolygonMode),
        "PM0 must not be emitted (firmware stub)"
    );
    assert!(
        !events.contains(&LaserEvent::FillPolygon),
        "FP must not be emitted (firmware stub)"
    );
}

#[test]
fn svg_raster_bottom_up_emits_descending_rows() {
    let svg_text = include_str!("filled_rect.svg");
    let doc = roxmltree::Document::parse(svg_text).unwrap();

    let dpi = 600u32;
    let config = EpilogConfig {
        inner: ConversionConfig {
            dpi: 96.0,
            origin: [Some(0.0), Some(0.0)],
            extra_attribute_name: None,
            optimize_path_order: false,
            selector_filter: None,
            starting_point: [None; 2],
            ..Default::default()
        },
        title: "bottom-up-test".to_string(),
        autofocus: false,
        tolerance: 25.4 / f64::from(dpi),
        dpi,
        rasters: vec![svg2epilog::RasterConfig {
            power: 50,
            speed: 100,
            ..Default::default()
        }],
        raster_bottom_up: true,
        raster_air_assist: None,
        vectors: vec![],
        vector_air_assist: None,
    };

    let mut data = vec![];
    svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data)
        .expect("SVG conversion produced an error");

    let events = Simulator::parse(&data).expect("simulator parse failed");
    assert!(events.iter().any(|e| matches!(
        e,
        LaserEvent::BeginRaster {
            bottom_up: true,
            ..
        }
    )));

    let ys: Vec<u32> = events
        .iter()
        .filter_map(|e| match e {
            LaserEvent::RasterRow { y, .. } => Some(*y),
            _ => None,
        })
        .collect();
    assert!(ys.len() >= 2, "expected at least 2 raster rows");
    assert!(
        ys.windows(2).all(|w| matches!(w, [a, b] if a > b)),
        "expected strictly descending Y order in bottom-up mode, got first few: {:?}",
        ys.get(..5.min(ys.len()))
    );
}

#[test]
fn json_config_multi_layer_roundtrip() {
    let json = r#"{
        "title": "multi-layer",
        "dpi": 600,
        "raster_bottom_up": true,
        "vectors": [
            { "selector_filter": ".mark", "power": 25, "speed": 90, "frequency": 500 },
            { "selector_filter": ".score", "power": 50, "speed": 60, "frequency": 1000, "air_assist": false },
            { "selector_filter": ".cut", "power": 100, "speed": 15, "frequency": 500, "air_assist": true }
        ]
    }"#;

    let config: EpilogConfig = serde_json::from_str(json).expect("deserialize JSON config");
    let reserialized = serde_json::to_string_pretty(&config).expect("serialize JSON config");
    let roundtripped: EpilogConfig =
        serde_json::from_str(&reserialized).expect("re-deserialize JSON config");
    assert_eq!(config, roundtripped);

    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20mm" height="20mm" viewBox="0 0 20 20">
        <line class="mark" x1="1" y1="1" x2="10" y2="1" stroke="black"/>
        <line class="score" x1="1" y1="5" x2="10" y2="5" stroke="black"/>
        <line class="cut" x1="1" y1="10" x2="10" y2="10" stroke="black"/>
    </svg>"#;
    let doc = roxmltree::Document::parse(svg).unwrap();

    let mut data = vec![];
    svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data).expect("svg_to_epilog");

    let events = Simulator::parse(&data).expect("parse");
    let vec_settings: Vec<(u8, u8, u16, Option<bool>)> = events
        .iter()
        .filter_map(|e| match e {
            LaserEvent::VectorSettings {
                power,
                speed,
                freq,
                air_assist,
            } => Some((*power, *speed, *freq, *air_assist)),
            _ => None,
        })
        .collect();
    assert_eq!(
        vec_settings,
        vec![
            (25, 90, 500, None),
            (50, 60, 1000, Some(false)),
            (100, 15, 500, Some(true)),
        ]
    );
}

#[test]
fn multi_layer_raster_roundtrip() {
    let json = r#"{
        "title": "multi-raster",
        "dpi": 300,
        "raster_bottom_up": true,
        "raster_air_assist": false,
        "rasters": [
            { "selector_filter": ".light", "power": 25, "speed": 90 },
            { "selector_filter": ".dark", "power": 80, "speed": 40, "air_assist": true }
        ],
        "vectors": []
    }"#;

    let config: EpilogConfig = serde_json::from_str(json).expect("deserialize JSON config");
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="30mm" height="20mm" viewBox="0 0 30 20">
        <rect class="light" x="2" y="2" width="5" height="5" fill="black" stroke="none"/>
        <rect class="dark" x="15" y="2" width="5" height="5" fill="black" stroke="none"/>
    </svg>"#;
    let doc = roxmltree::Document::parse(svg).unwrap();

    let mut data = vec![];
    svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data).expect("svg_to_epilog");

    let events = Simulator::parse(&data).expect("parse");
    let raster_blocks: Vec<(u8, u8, bool, Option<bool>)> = events
        .iter()
        .filter_map(|e| match e {
            LaserEvent::BeginRaster {
                power,
                speed,
                bottom_up,
                air_assist,
                ..
            } => Some((*power, *speed, *bottom_up, *air_assist)),
            _ => None,
        })
        .collect();
    assert_eq!(
        raster_blocks,
        vec![(25, 90, true, Some(false)), (80, 40, true, Some(true))]
    );
}

#[hegel::test]
fn driver_state_machine(tc: TestCase) {
    let dpi = tc.draw(gs::sampled_from(&SUPPORTED_DPIS));
    let autofocus = tc.draw(gs::booleans());
    let n_ops = tc.draw(gs::integers::<usize>().min_value(1).max_value(40));

    let mut driver = EpilogDriver::new(Vec::new(), dpi);
    driver.begin_job("sm", autofocus).unwrap();

    type VecSettings = (u8, u8, u16, Option<bool>);
    type ExpectedRow = (u32, u32, bool, Vec<u8>);
    type ExpectedBlock = (RasterMode, u8, u8, bool, Option<bool>, Vec<ExpectedRow>);

    let mut expected_moves: Vec<(bool, i32, i32, Option<VecSettings>)> = Vec::new();
    let mut expected_blocks: Vec<ExpectedBlock> = Vec::new();
    let mut latched_bottom_up = false;
    let mut active_vec_settings: Option<VecSettings> = None;
    let mut seen_vector = false;
    let mut seen_raster_after_vector = false;

    for _ in 0..n_ops {
        match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
            0 => {
                let power = tc.draw(gs::integers::<u8>().min_value(0).max_value(100));
                let speed = tc.draw(gs::integers::<u8>().min_value(1).max_value(100));
                let freq = tc.draw(gs::integers::<u16>().min_value(10).max_value(5000));
                let air = draw_tristate(&tc);
                driver.set_vector_settings(power, speed, freq, air).unwrap();
                active_vec_settings = Some((power, speed, freq, air));
            }
            1 => {
                let x = tc.draw(gs::integers::<i32>().min_value(0).max_value(10_000));
                let y = tc.draw(gs::integers::<i32>().min_value(0).max_value(10_000));
                driver.move_to(x, y).unwrap();
                expected_moves.push((true, x, y, None));
                seen_vector = true;
                if seen_raster_after_vector {
                    tc.event("vector_raster_vector");
                }
            }
            2 => {
                let x = tc.draw(gs::integers::<i32>().min_value(0).max_value(10_000));
                let y = tc.draw(gs::integers::<i32>().min_value(0).max_value(10_000));
                driver.line_to(x, y).unwrap();
                expected_moves.push((false, x, y, active_vec_settings));
                seen_vector = true;
                if seen_raster_after_vector {
                    tc.event("vector_raster_vector");
                }
            }
            _ => {
                if seen_vector {
                    seen_raster_after_vector = true;
                }
                // Exiting HP-GL resets active HP-GL settings until set_vector_settings is called again.
                active_vec_settings = None;

                let is_3d = tc.draw(gs::booleans());
                let power = tc.draw(gs::integers::<u8>().min_value(0).max_value(100));
                let speed = tc.draw(gs::integers::<u8>().min_value(1).max_value(100));
                let bottom_up = tc.draw(gs::booleans());
                latched_bottom_up |= bottom_up;
                let air = draw_tristate(&tc);
                let x_base = tc.draw(gs::integers::<u32>().min_value(0).max_value(1000));
                let n_rows = tc.draw(gs::integers::<usize>().min_value(1).max_value(5));
                let row_len = tc.draw(gs::integers::<usize>().min_value(1).max_value(4));
                let block_w = if is_3d {
                    row_len as u32
                } else {
                    (row_len * 8) as u32
                };

                if is_3d {
                    driver
                        .begin_raster_3d(power, speed, block_w, n_rows as u32, bottom_up, air)
                        .unwrap();
                } else {
                    driver
                        .begin_raster(power, speed, block_w, n_rows as u32, bottom_up, air)
                        .unwrap();
                }

                let mut block_rows = Vec::new();
                let mut ltr = true;
                for y in 0..n_rows {
                    let row = tc.draw(
                        gs::vecs(gs::integers::<u8>())
                            .min_size(row_len)
                            .max_size(row_len),
                    );
                    if is_3d {
                        driver.write_raster_line_3d(x_base, y as u32, &row).unwrap();
                    } else {
                        driver.write_raster_line(x_base, y as u32, &row).unwrap();
                    }
                    if let (Some(first), Some(last)) = (
                        row.iter().position(|&b| b != 0),
                        row.iter().rposition(|&b| b != 0),
                    ) {
                        let trimmed = row.get(first..=last).unwrap();
                        let x_exp = if is_3d {
                            x_base + first as u32
                        } else {
                            x_base + first as u32 * 8
                        };
                        let data_exp: Vec<u8> = if ltr {
                            trimmed.to_vec()
                        } else if is_3d {
                            trimmed.iter().copied().rev().collect()
                        } else {
                            trimmed
                                .iter()
                                .copied()
                                .map(u8::reverse_bits)
                                .rev()
                                .collect()
                        };
                        block_rows.push((x_exp, y as u32, !ltr, data_exp));
                        ltr = !ltr;
                    }
                }
                driver.end_raster().unwrap();
                expected_blocks.push((
                    if is_3d {
                        RasterMode::Greyscale3D
                    } else {
                        RasterMode::Bitmap
                    },
                    power,
                    speed,
                    latched_bottom_up,
                    air,
                    block_rows,
                ));
            }
        }
    }

    driver.end_job().unwrap();
    let events = Simulator::parse(&driver.into_inner()).expect("state machine stream must parse");

    // 1. Track active VectorSettings across every MoveTo/LineTo (including across raster switches).
    let mut parsed_moves = Vec::new();
    let mut cur_vec: Option<VecSettings> = None;
    for event in &events {
        match *event {
            LaserEvent::VectorSettings {
                power,
                speed,
                freq,
                air_assist,
            } => {
                cur_vec = Some((power, speed, freq, air_assist));
            }
            LaserEvent::BeginRaster { .. } => {
                cur_vec = None;
            }
            LaserEvent::MoveTo { x, y } => parsed_moves.push((true, x, y, None)),
            LaserEvent::LineTo { x, y } => parsed_moves.push((false, x, y, cur_vec)),
            _ => {}
        }
    }
    assert_eq!(parsed_moves, expected_moves);

    // 2. Verify every raster block's settings, rtl reset-to-LTR, x offsets, and decoded bytes.
    let mut parsed_blocks = Vec::new();
    let mut cur: Option<ExpectedBlock> = None;
    for event in &events {
        match event {
            LaserEvent::BeginRaster {
                mode,
                power,
                speed,
                bottom_up,
                air_assist,
                ..
            } => {
                assert!(cur.is_none(), "nested BeginRaster without EndRaster");
                cur = Some((
                    mode.clone(),
                    *power,
                    *speed,
                    *bottom_up,
                    *air_assist,
                    Vec::new(),
                ));
            }
            LaserEvent::RasterRow { x, y, rtl, data } => {
                let block = cur.as_mut().expect("RasterRow outside BeginRaster");
                block.5.push((*x, *y, *rtl, data.to_vec()));
            }
            LaserEvent::EndRaster => {
                parsed_blocks.push(cur.take().expect("EndRaster without BeginRaster"));
            }
            _ => {}
        }
    }
    assert!(cur.is_none(), "unclosed BeginRaster");
    assert_eq!(parsed_blocks, expected_blocks);
    assert!(events.contains(&LaserEvent::JobEnd));
}

// 1x1 opaque black PNG (valid minimal PNG for <image> tests)
const BLACK_1X1_PNG_DATA_URI: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYGAAAAAEAAH2FzhVAAAAAElFTkSuQmCC";

#[hegel::test]
fn svg_pipeline_black_box_implications(tc: TestCase) {
    let dpi = tc.draw(gs::sampled_from(&[75u32, 150, 300]));
    let bottom_up = tc.draw(gs::booleans());
    let origin_x = f64::from(tc.draw(gs::integers::<u8>().min_value(0).max_value(10)));
    let origin_y = f64::from(tc.draw(gs::integers::<u8>().min_value(0).max_value(10)));
    let include_fill = tc.draw(gs::booleans());
    let include_image = tc.draw(gs::booleans());
    let include_v1 = tc.draw(gs::booleans());
    let include_v2_curve = tc.draw(gs::booleans());

    let mut body = String::new();
    // Always include an element that matches none of the layer selectors.
    body.push_str(
        r#"<rect class="ignored" x="-10" y="-10" width="4" height="4" fill="black" stroke="black"/>"#,
    );

    use std::fmt::Write as _;
    if include_fill {
        let rx = tc.draw(gs::integers::<i32>().min_value(-20).max_value(20));
        let ry = tc.draw(gs::integers::<i32>().min_value(-20).max_value(20));
        let rw = tc.draw(gs::integers::<i32>().min_value(2).max_value(8));
        let rh = tc.draw(gs::integers::<i32>().min_value(2).max_value(8));
        let _ = write!(
            body,
            r#"<rect class="r1" x="{rx}" y="{ry}" width="{rw}" height="{rh}" fill="black" stroke="none"/>"#
        );
    }
    let mut image_in_viewport = false;
    if include_image {
        let ix = tc.draw(gs::integers::<i32>().min_value(-15).max_value(20));
        let iy = tc.draw(gs::integers::<i32>().min_value(-15).max_value(20));
        let iw = tc.draw(gs::integers::<i32>().min_value(2).max_value(6));
        let ih = tc.draw(gs::integers::<i32>().min_value(2).max_value(6));
        image_in_viewport = ix + iw > 0 && iy + ih > 0;
        let _ = write!(
            body,
            r#"<image class="r2" x="{ix}" y="{iy}" width="{iw}" height="{ih}" preserveAspectRatio="none" href="{BLACK_1X1_PNG_DATA_URI}"/>"#
        );
        tc.event("has_image");
    }
    if include_v1 {
        let lx1 = tc.draw(gs::integers::<i32>().min_value(-20).max_value(20));
        let ly1 = tc.draw(gs::integers::<i32>().min_value(-20).max_value(20));
        let lx2 = lx1 + tc.draw(gs::integers::<i32>().min_value(2).max_value(10));
        let ly2 = ly1 + tc.draw(gs::integers::<i32>().min_value(2).max_value(10));
        let _ = write!(
            body,
            r#"<line class="v1" x1="{lx1}" y1="{ly1}" x2="{lx2}" y2="{ly2}" stroke="black"/>"#
        );
    }
    if include_v2_curve {
        let cx0 = tc.draw(gs::integers::<i32>().min_value(-15).max_value(15));
        let cy0 = tc.draw(gs::integers::<i32>().min_value(-15).max_value(15));
        let cx1 = cx0 + tc.draw(gs::integers::<i32>().min_value(1).max_value(8));
        let cy1 = cy0 + tc.draw(gs::integers::<i32>().min_value(1).max_value(8));
        let cx2 = cx1 + tc.draw(gs::integers::<i32>().min_value(1).max_value(8));
        let cy2 = cy0;
        let _ = write!(
            body,
            r#"<path class="v2" d="M {cx0},{cy0} Q {cx1},{cy1} {cx2},{cy2}" fill="none" stroke="black"/>"#
        );
        tc.event("has_curve");
    }

    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="40mm" height="40mm" viewBox="0 0 40 40">{body}</svg>"#
    );
    let doc = roxmltree::Document::parse(&svg).unwrap();
    let config = EpilogConfig {
        inner: ConversionConfig {
            origin: [Some(origin_x), Some(origin_y)],
            ..Default::default()
        },
        title: "implications".to_string(),
        dpi,
        raster_bottom_up: bottom_up,
        rasters: vec![
            svg2epilog::RasterConfig {
                selector_filter: Some(".r1".to_string()),
                power: 40,
                speed: 90,
                air_assist: None,
            },
            svg2epilog::RasterConfig {
                selector_filter: Some(".r2".to_string()),
                power: 75,
                speed: 60,
                air_assist: Some(true),
            },
        ],
        vectors: vec![
            svg2epilog::VectorConfig {
                selector_filter: Some(".v1".to_string()),
                power: 30,
                speed: 80,
                frequency: 500,
                air_assist: Some(false),
            },
            svg2epilog::VectorConfig {
                selector_filter: Some(".v2".to_string()),
                power: 95,
                speed: 20,
                frequency: 1000,
                air_assist: Some(true),
            },
        ],
        ..Default::default()
    };

    let mut data = Vec::new();
    svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data).expect("svg_to_epilog");
    let events = Simulator::parse(&data).expect("parse");

    // Implication 1 (Selector isolation): absent matching elements => zero rows / lines.
    if !include_fill && !include_image {
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, LaserEvent::RasterRow { .. }))
        );
    }
    if !include_v1 && !include_v2_curve {
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, LaserEvent::LineTo { .. }))
        );
    }

    // Implication 2 (in-viewport <image> implies Greyscale3D raster mode).
    if image_in_viewport {
        assert!(
            events.iter().any(|e| matches!(
                e,
                LaserEvent::BeginRaster {
                    mode: RasterMode::Greyscale3D,
                    speed: 60,
                    air_assist: Some(true),
                    ..
                }
            )),
            "expected Greyscale3D BeginRaster for in-viewport image, got events: {events:?}\nsvg={svg}\nraw={:?}",
            String::from_utf8_lossy(&data)
        );
    }

    // Implication 3 (Raster-before-vector): every EndRaster precedes the first MoveTo/LineTo.
    let last_end_raster = events
        .iter()
        .rposition(|e| matches!(e, LaserEvent::EndRaster));
    let first_vector = events
        .iter()
        .position(|e| matches!(e, LaserEvent::MoveTo { .. } | LaserEvent::LineTo { .. }));
    if let (Some(r_end), Some(v_start)) = (last_end_raster, first_vector) {
        assert!(
            r_end < v_start,
            "raster block ended at {r_end} after vector started at {v_start}"
        );
    }

    // Implication 4 (Multi-layer vector ordering): v1 settings strictly precede v2 settings.
    if include_v1 && include_v2_curve {
        let pos_v1 = events.iter().position(|e| {
            matches!(
                e,
                LaserEvent::VectorSettings {
                    power: 30,
                    speed: 80,
                    ..
                }
            )
        });
        let pos_v2 = events.iter().position(|e| {
            matches!(
                e,
                LaserEvent::VectorSettings {
                    power: 95,
                    speed: 20,
                    ..
                }
            )
        });
        assert!(
            matches!((pos_v1, pos_v2), (Some(a), Some(b)) if a < b),
            "expected v1 settings before v2 settings: v1={pos_v1:?}, v2={pos_v2:?}"
        );
    }

    // Implication 5 (Non-negative origin): origin >= 0 implies every vector coordinate is >= 0.
    for event in &events {
        if let LaserEvent::MoveTo { x, y } | LaserEvent::LineTo { x, y } = *event {
            assert!(
                x >= 0 && y >= 0,
                "negative vector coordinate ({x}, {y}) despite non-negative origin"
            );
        }
    }

    // Implication 6 (Row direction): bottom_up => strictly descending Y per block; else ascending.
    let mut block_ys: Vec<u32> = Vec::new();
    for event in &events {
        match event {
            LaserEvent::BeginRaster { .. } => block_ys.clear(),
            LaserEvent::RasterRow { y, .. } => block_ys.push(*y),
            LaserEvent::EndRaster => {
                for pair in block_ys.windows(2) {
                    if let [a, b] = pair {
                        if bottom_up {
                            assert!(a > b, "expected descending Y in bottom-up mode: {a} <= {b}");
                        } else {
                            assert!(a < b, "expected ascending Y in top-down mode: {a} >= {b}");
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn simulator_rejects_vector_only_job_without_pcl_raster_speed() {
    let prn = concat!(
        "\x1B%-12345X@PJL JOB NAME=hang_test\r\n",
        "\x1BE@PJL ENTER LANGUAGE=PCL\r\n",
        "\x1B&y1A\x1B*t150R",
        "\x1B%1BIN;WA2;XR200;YP18;ZS80;PU77,77;PD1423,77;PU;",
        "\x1BE\x1B%-12345X@PJL EOJ \r\n\0\0\0\0\0\0\0\0"
    );
    let err = Simulator::parse(prn.as_bytes()).expect_err("must reject missing &z#S raster speed");
    assert!(
        err.message.contains("raster speed"),
        "unexpected error: {err}"
    );
}

#[test]
fn simulator_rejects_zero_pcl_raster_speed() {
    let prn = concat!(
        "\x1B%-12345X@PJL JOB NAME=zero_speed\r\n",
        "\x1BE@PJL ENTER LANGUAGE=PCL\r\n",
        "\x1B*t150R\x1B&z0S",
        "\x1B%1BIN;XR200;YP18;ZS80;PU77,77;PD1423,77;PU;",
        "\x1BE\x1B%-12345X@PJL EOJ \r\n\0\0\0\0\0\0\0\0"
    );
    let err = Simulator::parse(prn.as_bytes()).expect_err("must reject 0% raster speed");
    assert!(
        err.message.contains("raster speed"),
        "unexpected error: {err}"
    );
}

#[test]
fn driver_vector_only_job_sets_nonzero_pcl_raster_speed() {
    let mut driver = EpilogDriver::new(Vec::new(), 150);
    driver.begin_job("vec_only", true).unwrap();
    // Machine default (None) is already active after IN;, so no WA2; is needed.
    driver.set_vector_settings(18, 80, 200, None).unwrap();
    driver.move_to(77, 77).unwrap();
    driver.line_to(1423, 77).unwrap();
    // Switching to Some(true) emits WA1; once; repeating it does not re-emit WA1;.
    driver.set_vector_settings(18, 80, 200, Some(true)).unwrap();
    driver.move_to(0, 0).unwrap();
    driver.line_to(50, 50).unwrap();
    driver.set_vector_settings(18, 80, 200, Some(true)).unwrap();
    driver.move_to(50, 50).unwrap();
    driver.line_to(100, 100).unwrap();
    // Switching back to None emits WA2; once.
    driver.set_vector_settings(18, 80, 200, None).unwrap();
    driver.move_to(100, 100).unwrap();
    driver.line_to(150, 150).unwrap();
    driver.end_job().unwrap();

    let data = driver.into_inner();
    assert!(
        data.windows(7).any(|w| w == b"\x1B&z100S"),
        "expected \\x1B&z100S in PCL preamble"
    );
    assert_eq!(data.windows(4).filter(|w| *w == b"WA1;").count(), 1);
    assert_eq!(data.windows(4).filter(|w| *w == b"WA2;").count(), 1);
    Simulator::parse(&data).expect("vector-only job from EpilogDriver must pass simulator");
}

#[test]
fn simulator_enforces_firmware_constraints() {
    let hdr = "\x1B%-12345X@PJL JOB NAME=t\r\n\x1BE@PJL ENTER LANGUAGE=PCL\r\n\x1B*t150R\x1B&z100S";
    let eoj = "\x1BE\x1B%-12345X@PJL EOJ \r\n\0\0\0\0\0\0\0\0";

    // 1. Unaligned *b#W payload (not a multiple of 4 bytes).
    let unaligned = format!("{hdr}\x1B*r1A\x1B*b1A\x1B*b2W\x00\x7F\x1B*rC{eoj}");
    assert!(Simulator::parse(unaligned.as_bytes()).is_err());

    // 2. *b#W outside *r1A..*rC, or missing *b#A.
    let outside_raster = format!("{hdr}\x1B*b1A\x1B*b4W\x00\x7F\x00\x00{eoj}");
    assert!(Simulator::parse(outside_raster.as_bytes()).is_err());
    let missing_width = format!("{hdr}\x1B*r1A\x1B*b4W\x00\x7F\x00\x00\x1B*rC{eoj}");
    assert!(Simulator::parse(missing_width.as_bytes()).is_err());

    // 3. Zero HPGL vector speed (ZS0).
    let zero_vec_speed = format!("{hdr}\x1B%1BIN;YP50;ZS0;PU0,0;PD10,10;PU;{eoj}");
    assert!(Simulator::parse(zero_vec_speed.as_bytes()).is_err());

    // 4. Missing 8-byte post-EOJ trailer.
    let no_trailer = format!("{hdr}\x1BE\x1B%-12345X@PJL EOJ \r\n");
    assert!(Simulator::parse(no_trailer.as_bytes()).is_err());

    // 5. Default vector frequency (2500 Hz) applies when XR is omitted after IN;.
    let default_freq = format!("{hdr}\x1B%1BIN;YP50;ZS50;PU0,0;PD10,10;PU;{eoj}");
    let events = Simulator::parse(default_freq.as_bytes()).expect("default 2500 Hz should parse");
    assert!(events.iter().any(|e| matches!(
        e,
        LaserEvent::VectorSettings {
            power: 50,
            speed: 50,
            freq: 2500,
            air_assist: None,
        }
    )));

    // 6. Out-of-range parameters are rejected.
    for bad in [
        format!("{hdr}\x1B*t123R{eoj}"),
        format!("{hdr}\x1B&y101P{eoj}"),
        format!("{hdr}\x1B&z101S{eoj}"),
        format!("{hdr}\x1B&z3A{eoj}"),
        format!("{hdr}\x1B%1BIN;XR5001;{eoj}"),
        format!("{hdr}\x1B%1BIN;YP101;{eoj}"),
        format!("{hdr}\x1B%1BIN;WA3;{eoj}"),
    ] {
        assert!(
            Simulator::parse(bad.as_bytes()).is_err(),
            "expected error for: {bad:?}"
        );
    }
}

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" stroke="black">
    <path class="keep" d="M1 1L5 5"/>
    <path d="M6 6L7 7"/>
    <path class="keep" d="M10 10L15 15"/>
</svg>"#;

fn convert(args: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_svg2gcode"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(SVG.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn preview_shows_selected_strokes_and_travel() {
    let output = convert(&["--preview", "--selector-filter", ".keep"]);
    let svg = roxmltree::Document::parse(str::from_utf8(&output.stdout).unwrap()).unwrap();
    assert!(svg.root_element().has_tag_name("svg"));
    let paths = svg.descendants().filter(|node| node.has_tag_name("path"));
    assert!(paths.clone().any(|node| {
        node.attribute("stroke") == Some("green") && node.has_attribute("stroke-dasharray")
    }));
    assert_eq!(
        paths
            .filter(|node| node.attribute("stroke") == Some("red"))
            .count(),
        2
    );
}

#[test]
fn preview_respects_the_output_file() {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("preview.svg");
    let output = convert(&["--preview", "-o", path.to_str().unwrap()]);
    let contents = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    assert_eq!(output.stdout, b"");
    assert_eq!(contents, convert(&["--preview"]).stdout);
}

#[test]
fn preview_conflicts_with_settings_export() {
    let output = Command::new(env!("CARGO_BIN_EXE_svg2gcode"))
        .args(["--preview", "--export", "-"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("--preview") && error.contains("--export"));
    assert_eq!(output.stdout, b"");
}

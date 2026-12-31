//! The host and the gateway check the requests for signatures with the same filter, and read the rules
//! with the same reader.
#![allow(clippy::unwrap_used)]

use std::path::Path;

#[test]
fn the_filter_and_the_reader_here_are_those_of_the_pinned_gateway() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap();
    let pin: serde_json::Value =
        serde_json::from_str(&read("third_party/sekimore-gw/pin.json")).unwrap();
    let commit = pin["commit"].as_str().unwrap();
    let cargo = read("Cargo.toml");
    for name in [
        "sekimore-gw-signing ",
        "sekimore-gw-config ",
        "sekimore-gw-core ",
    ] {
        let line = cargo.lines().find(|l| l.starts_with(name)).unwrap();
        assert!(
            line.contains(&format!("rev = \"{commit}\"")),
            "move Cargo.toml and third_party/sekimore-gw/pin.json together: {line}, and {commit}"
        );
    }
}

//! The host and the gateway check the requests for signatures with the same filter.
#![allow(clippy::unwrap_used)]

use std::path::Path;

#[test]
fn the_filter_here_is_that_of_the_pinned_gateway() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap();
    let pin: serde_json::Value =
        serde_json::from_str(&read("third_party/sekimore-gw/pin.json")).unwrap();
    let commit = pin["commit"].as_str().unwrap();
    let cargo = read("Cargo.toml");
    let mut lines = cargo.lines();
    let filter = lines
        .find(|l| l.starts_with("sekimore-gw-signing "))
        .unwrap();
    assert!(
        filter.contains(&format!("rev = \"{commit}\"")),
        "move Cargo.toml and third_party/sekimore-gw/pin.json together: {filter}, and {commit}"
    );
}

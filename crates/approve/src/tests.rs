use super::*;

/// sekimore-gw's own vectors (its test/netns/approval-vectors.json): messages and signatures made
/// by a second program.
#[test]
fn the_message_and_the_signature_are_the_gateways() {
    let v: Value = serde_json::from_str(include_str!("approval-vectors.json")).unwrap();
    let hex = |s: &str| -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    };
    let text = |v: &Value| v.as_str().unwrap().to_string();
    let key = Key::from_seed(
        &hex(v["secret_key_hex"].as_str().unwrap())
            .try_into()
            .unwrap(),
    );
    let vectors = v["vectors"].as_array().unwrap();
    assert!(vectors.len() >= 3);
    for c in vectors {
        let (t, r) = (&c["tenant"], &c["request"]);
        let zone = Zone {
            name: text(&c["name"]),
            trusted: r["trusted"].as_bool().unwrap(),
            mac: text(&t["mac"]),
            address: text(&t["address"]),
            peer_mac: text(&t["peer"]["mac"]),
            peer_address: text(&t["peer"]["address"]),
        };
        let keys: Vec<String> = serde_json::from_value(r["caller_keys"].clone()).unwrap();
        let doc = |k: &str| BASE64_STANDARD.decode(r[k].as_str().unwrap()).unwrap();
        let (config, settings) = (doc("config_base64"), doc("settings_base64"));
        let m = key::Statement {
            zone: &zone,
            instance: r["instance"].as_str().unwrap(),
            token: r["token"].as_str().unwrap(),
            approval_id: r["approval_id"].as_str().unwrap(),
            project: r["project"].as_str().unwrap(),
            caller_keys: &keys,
            config: &config,
            settings: &settings,
        }
        .message();
        assert_eq!(m, hex(c["message_hex"].as_str().unwrap()), "{}", c["what"]);
        assert_eq!(b64(&key.sign(&m)), text(&r["signature_base64"]));
        assert_eq!(key.public(), text(&c["public_key"]));
    }
}

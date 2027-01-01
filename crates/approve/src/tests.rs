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

#[test]
fn the_secrets_of_a_copy_are_for_the_forge_its_rules_name() {
    let of = |yml: &str| secrets(yml.as_bytes(), &[]);
    let one = |trusted, name: &str, forge: Option<&str>| Secret {
        trusted,
        name: name.into(),
        forge: forge.map(String::from),
    };
    let forge = "allow_domains: [github.com, api.github.com, npm.example]\nforges: [{host: github.com, repos: [{name: sekimore/x}]}]\n";
    let r = of(&format!(
        "{forge}secrets:\n  github: {{to: [github.com, api.github.com], as: forge, zone: both}}\n  npm: {{to: [npm.example], as: bearer, zone: sandbox}}\n"
    ))
    .unwrap();
    assert_eq!(
        r,
        [
            one(false, "github", Some("github.com")),
            one(false, "npm", None),
            one(true, "github", Some("github.com")),
        ]
    );
    assert_eq!(of("allow_domains: [a.example]\n").unwrap(), []);
    // rules the gateway's reader refuses are no rules here
    assert!(of("secrets: 5\n").is_err());
}

/// A gateway with these tenants.
struct Tenants(Value);

impl Gateway for Tenants {
    fn call(&self, _: &str, _: &str, _: Option<&Value>) -> Result<(u16, Value), String> {
        Ok((200, json!({ "tenants": self.0 })))
    }

    fn manage(&self, _: &[String]) -> Result<(), String> {
        unreachable!()
    }

    fn way_out(&self) -> Result<bool, String> {
        unreachable!()
    }
}

#[test]
fn a_zone_open_by_private_hosts_alone_is_open_and_what_the_gateway_says_is_made_safe() {
    let zone = Zone {
        name: "sandbox".into(),
        trusted: false,
        mac: String::new(),
        address: String::new(),
        peer_mac: String::new(),
        peer_address: String::new(),
    };
    let of = |applied: Value| {
        let row = json!({"name": "sandbox", "state": "up", "allow_domains": 0, "allow_tcp": 0, "applied": applied,
            "allow_private": ["a\u{1b}[2K in 10.0.0.0/24"], "allow_private_closed": ["a\u{1b}[2K in 10.0.0.0/24"]});
        in_force(&Tenants(json!([row])), std::slice::from_ref(&zone), "k").unwrap()
    };
    assert_eq!(of(Value::Null), [InForce::OwnFile { entries: 1 }]);
    let r = of(json!({"project": "p", "approval_id": "1", "key": "k", "trusted": false}));
    let safe = ["a\\u{1b}[2K in 10.0.0.0/24".to_string()];
    assert_eq!(r[0].private(), (&safe[..], &safe[..]));
}

#[test]
fn the_models_of_an_approved_copy_with_their_hosts_by_zone() {
    let doc = "allow_domains: [bedrock-runtime.us-east-1.amazonaws.com, bedrock.us-east-1.amazonaws.com, api.anthropic.com]\n\
        model_credentials:\n  \
          bedrock: {to: [bedrock.us-east-1.amazonaws.com, bedrock-runtime.us-east-1.amazonaws.com], as: aws-sigv4}\n  \
          anthropic: {to: [api.anthropic.com], as: 'header:X-Api-Key', zone: both}\n";
    let m = models(doc.as_bytes(), &[]).unwrap();
    let rows: Vec<String> = m
        .iter()
        .map(|m| {
            format!(
                "{} {} {} {:?} {:?} {}",
                m.trusted,
                m.name,
                m.kind,
                m.region,
                m.header,
                m.hosts.join(",")
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            "false bedrock aws-sigv4 Some(\"us-east-1\") None bedrock-runtime.us-east-1.amazonaws.com,bedrock.us-east-1.amazonaws.com",
            "false anthropic header None Some(\"x-api-key\") api.anthropic.com",
            "true anthropic header None Some(\"x-api-key\") api.anthropic.com",
        ]
    );
    assert!(models(b"allow_domains: []\n", &[]).unwrap().is_empty());
    let e = models(
        b"model_credentials: {a: {to: [x.example], as: bearer}}\n",
        &[],
    )
    .unwrap_err();
    assert!(e.contains("not allowed"), "{e}");
}

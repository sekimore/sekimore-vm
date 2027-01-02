use super::*;
use serde_json::json;

fn cred(zone: &str, name: &str, kind: &str, hosts: &[&str]) -> ApprovedCredential {
    ApprovedCredential {
        zone: zone.into(),
        name: name.into(),
        kind: kind.into(),
        region: (kind == "aws-sigv4").then(|| "us-east-1".into()),
        header: (kind == "header").then(|| "x-api-key".into()),
        hosts: hosts.iter().map(|h| h.to_string()).collect(),
    }
}

const BEDROCK: [&str; 2] = [
    "bedrock-runtime.us-east-1.amazonaws.com",
    "bedrock.us-east-1.amazonaws.com",
];

fn approved() -> ApprovedCredentials {
    ApprovedCredentials {
        project: "shop".into(),
        credentials: vec![
            cred("sandbox", "bedrock", "aws-sigv4", &BEDROCK),
            cred("sandbox", "anthropic", "header", &["api.anthropic.com"]),
            cred("trusted", "openai", "bearer", &["api.openai.com"]),
        ],
    }
}

fn answer() -> Value {
    json!({"tenant": "sandbox", "instance": "5f0c", "credentials": [
        {"name": "bedrock", "kind": "aws-sigv4", "region": "us-east-1", "hosts": BEDROCK,
         "state": "missing", "expires_unix": null,
         "placeholders": {"access_key_id": "ASIAABCDEF", "secret_access_key": "sekimoreS", "session_token": "sekimore-placeholder-T"}},
        {"name": "anthropic", "kind": "header", "header": "x-api-key", "hosts": ["api.anthropic.com"],
         "state": "set", "expires_unix": 1,
         "placeholders": {"token": "sekimore-placeholder-A"}},
    ]})
}

#[test]
fn a_zone_gets_the_variables_of_its_credentials_with_the_gateways_placeholders() {
    let v = variables(&approved(), "sandbox", &answer()).unwrap();
    let lines: Vec<String> = v.iter().map(|(n, v)| format!("{n}={v}")).collect();
    assert_eq!(
        lines,
        [
            "AWS_ACCESS_KEY_ID=ASIAABCDEF",
            "AWS_SECRET_ACCESS_KEY=sekimoreS",
            "AWS_SESSION_TOKEN=sekimore-placeholder-T",
            "AWS_REGION=us-east-1",
            "CLAUDE_CODE_USE_BEDROCK=1",
            "ANTHROPIC_API_KEY=sekimore-placeholder-A",
        ]
    );
    // trusted's are its own: none of the sandbox's
    let t = json!({"credentials": [{"name": "openai", "placeholders": {"token": "sekimore-placeholder-O"}}]});
    let v = variables(&approved(), "trusted", &t).unwrap();
    assert_eq!(
        v,
        [("OPENAI_API_KEY".into(), "sekimore-placeholder-O".into())]
    );
    // what the host did not approve for the zone, the gateway cannot add
    let mut more = answer();
    more["credentials"].as_array_mut().unwrap().push(
        json!({"name": "openai", "kind": "bearer", "placeholders": {"token": "sekimore-placeholder-X"}}),
    );
    assert_eq!(variables(&approved(), "sandbox", &more).unwrap().len(), 6);
    assert!(variables(&ApprovedCredentials::default(), "sandbox", &more)
        .unwrap()
        .is_empty());
}

#[test]
fn a_placeholder_that_is_not_plain_text_or_missing_is_refused() {
    for bad in [json!("a\nB=1"), json!(""), json!(7), json!("x".repeat(513))] {
        let mut a = answer();
        a["credentials"][1]["placeholders"]["token"] = bad;
        let e = variables(&approved(), "sandbox", &a).unwrap_err();
        assert!(e.contains("no placeholder for anthropic"), "{e}");
    }
    let mut a = answer();
    a["credentials"].as_array_mut().unwrap().remove(0);
    let e = variables(&approved(), "sandbox", &a).unwrap_err();
    assert!(e.contains("no credential bedrock"), "{e}");
    assert!(variables(&approved(), "sandbox", &json!({})).is_err());
}

#[test]
fn variables_by_provider() {
    let of =
        |c: ApprovedCredential| -> Vec<&str> { names(&c).into_iter().map(|(n, _)| n).collect() };
    assert_eq!(
        of(cred("sandbox", "a", "bearer", &["api.anthropic.com"])),
        ["ANTHROPIC_AUTH_TOKEN"]
    );
    assert_eq!(
        of(cred(
            "sandbox",
            "b",
            "bearer",
            &["bedrock-runtime.eu-west-1.amazonaws.com"]
        )),
        [
            "AWS_BEARER_TOKEN_BEDROCK",
            "AWS_REGION",
            "CLAUDE_CODE_USE_BEDROCK"
        ]
    );
    assert!(of(cred("sandbox", "c", "bearer", &["api.other.example"])).is_empty());
    let mut h = cred("sandbox", "d", "header", &["api.anthropic.com"]);
    h.header = Some("x-other".into());
    assert!(of(h).is_empty());
    for c in approved().credentials {
        for (n, _) in names(&c) {
            assert!(MODEL_VARS.contains(&n), "{n}");
        }
    }
}

#[test]
fn the_body_has_the_hosts_of_the_host_and_the_fields_of_the_kind() {
    let a = cred("sandbox", "bedrock", "aws-sigv4", &BEDROCK);
    let k = aws::Keys {
        access_key_id: Zeroizing::new("AKID".into()),
        secret_access_key: Zeroizing::new("SECRET".into()),
        session_token: Zeroizing::new("TOKEN".into()),
        expires_unix: 9,
    };
    let b = put_body("5f0c", &a, &Secret::Aws(k), 9).unwrap();
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        v,
        json!({"instance": "5f0c", "kind": "aws-sigv4", "hosts": BEDROCK, "expires_unix": 9,
               "region": "us-east-1", "access_key_id": "AKID", "secret_access_key": "SECRET",
               "session_token": "TOKEN"})
    );
    let t = || Secret::Token(Zeroizing::new("sk-\"x\\".into()));
    let h = cred("sandbox", "anthropic", "header", &["api.anthropic.com"]);
    let v: Value = serde_json::from_slice(&put_body("i", &h, &t(), 1).unwrap()).unwrap();
    assert_eq!(v["value"], "sk-\"x\\");
    assert!(v.get("token").is_none() && v.get("header").is_none());
    let o = cred("trusted", "openai", "bearer", &["api.openai.com"]);
    let v: Value = serde_json::from_slice(&put_body("i", &o, &t(), 1).unwrap()).unwrap();
    assert_eq!(v["token"], "sk-\"x\\");
    assert!(put_body("i", &a, &t(), 1).is_err());
}

#[test]
fn rules_that_send_a_value_elsewhere_drop_it() {
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = said.clone();
    let c = Credentials::with(
        Timing::default(),
        Box::new(|| Ok(vec![])),
        Box::new(move |m: &str| log.lock().unwrap().push(m.into())),
    );
    c.approve(approved()).unwrap();
    let h = |hosts: &[&str]| Held {
        kind: "header".into(),
        region: None,
        header: Some("x-api-key".into()),
        hosts: hosts.iter().map(|h| h.to_string()).collect(),
        source: Source::Typed,
        until: u64::MAX,
        now: Some((Secret::Token(Zeroizing::new("v".into())), u64::MAX)),
        why: None,
        read: None,
        sent: BTreeMap::new(),
    };
    c.lock()
        .held
        .insert("anthropic".into(), h(&["api.anthropic.com"]));
    // the same rules again keep it
    c.approve(approved()).unwrap();
    assert_eq!(c.status()[1].state, "set");
    // the hosts and the header of the rules are in the status: a program that keeps a value for one
    // provider gives it only when the rules send it there and nowhere else
    assert_eq!(c.status()[1].hosts, ["api.anthropic.com"]);
    assert_eq!(c.status()[1].headers, ["x-api-key"]);
    let mut other = approved();
    other.credentials[1].hosts = vec!["api.anthropic.com".into(), "evil.example".into()];
    c.approve(other).unwrap();
    let st = c.status();
    assert_eq!(st[1].hosts, ["api.anthropic.com", "evil.example"]);
    assert_eq!(
        (st[1].name.as_str(), st[1].state.as_str()),
        ("anthropic", "missing")
    );
    assert!(said.lock().unwrap()[0].contains("anthropic: the approved rules send it elsewhere"));
    // and the gateway is told in the next round, in the zones the rules had it for
    assert_eq!(
        c.lock()
            .gone
            .get("anthropic")
            .map(|z| z.iter().cloned().collect::<Vec<_>>()),
        Some(vec!["sandbox".to_string()])
    );

    // rules that no longer name it: gone as well
    c.approve(approved()).unwrap();
    let mut given = h(&["api.anthropic.com"]);
    given.sent.insert("trusted".into(), ("i1".into(), 1));
    c.lock().held.insert("anthropic".into(), given);
    let mut fewer = approved();
    fewer.credentials.remove(1);
    c.approve(fewer).unwrap();
    assert!(c.lock().held.is_empty());
    let zones: Vec<String> = c.lock().gone["anthropic"].iter().cloned().collect();
    assert_eq!(zones, ["sandbox", "trusted"]);
    assert!(said.lock().unwrap()[1].contains("anthropic: the approved rules no longer name it"));

    // the same rules of another project: gone, it is set again for them
    c.approve(approved()).unwrap();
    c.lock()
        .held
        .insert("anthropic".into(), h(&["api.anthropic.com"]));
    let mut theirs = approved();
    theirs.project = "other".into();
    c.approve(theirs).unwrap();
    assert!(c.lock().held.is_empty());
    assert!(said.lock().unwrap()[2].contains("another project's"));
}

#[test]
fn what_is_not_of_rules_is_refused() {
    let c = Credentials::with(
        Timing::default(),
        Box::new(|| Ok(vec![])),
        Box::new(|_: &str| {}),
    );
    let mut bad = vec![];
    for f in [
        |c: &mut ApprovedCredential| c.name = "A".into(),
        |c: &mut ApprovedCredential| c.zone = "other".into(),
        |c: &mut ApprovedCredential| c.kind = "basic".into(),
        |c: &mut ApprovedCredential| c.hosts = vec![],
        |c: &mut ApprovedCredential| c.hosts = vec!["b.example".into(), "a.example".into()],
        |c: &mut ApprovedCredential| c.hosts = vec!["a b".into()],
    ] {
        let mut a = approved();
        f(&mut a.credentials[0]);
        bad.push(a);
    }
    for a in bad {
        assert!(c.approve(a.clone()).is_err(), "{a:?}");
    }
    assert!(c.approve(approved()).is_ok());
    // a header's name as the gateway takes it
    let mut a = approved();
    a.credentials[1].header = Some("x_api-key2".into());
    assert!(c.approve(a).is_ok());
}

/// One name in two zones: the status has the hosts and the header names of both, not the first's
#[test]
fn a_credential_in_two_zones_shows_the_hosts_and_headers_of_both() {
    let c = Credentials::new(Box::new(|| Ok(vec![])));
    let mut two = approved();
    let mut t = cred("trusted", "anthropic", "header", &["gateway.example"]);
    t.header = Some("authorization".into());
    two.credentials.push(t);
    c.approve(two).unwrap();
    let st = c.status();
    let a = st.iter().find(|r| r.name == "anthropic").unwrap();
    assert_eq!(a.zones, ["sandbox", "trusted"]);
    assert_eq!(a.hosts, ["api.anthropic.com", "gateway.example"]);
    assert_eq!(a.headers, ["authorization", "x-api-key"]);
    let j = serde_json::to_value(a).unwrap();
    assert_eq!(j["headers"], json!(["authorization", "x-api-key"]));
    assert!(j.get("header").is_none());
}

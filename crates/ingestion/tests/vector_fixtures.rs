mod support;
use metrilark_ingestion::{
    SourceClass, fingerprint::*, ids::*, privacy::stage_one, validation::EventValidator,
    visitor::visitor_id,
};
use secrecy::ExposeSecret;
use std::collections::BTreeMap;
use support::*;

#[test]
fn all_fingerprint_vectors_and_relations() {
    fingerprint_document("vectors/fingerprint.json");
}
/// ADR-0011: the pair enters the tag of a signal and of nothing else.
#[test]
fn all_engagement_fingerprint_vectors_and_relations() {
    fingerprint_document("vectors/engagement.json");
}
#[test]
fn engagement_payloads_are_accepted_or_refused_as_the_vectors_say() {
    let document = load("vectors/engagement.json");
    let validator = EventValidator::new().expect("validator");
    for vector in document["payloads"].as_array().expect("payloads") {
        let id = &vector["id"];
        let source = source(&vector["source_class"]);
        let result = validator.validate(&vector["payload"].to_string(), source);
        if vector["rejected_by"].is_null() {
            let event = result.unwrap_or_else(|error| panic!("{id}: {error:?}"));
            assert_eq!(
                event.engagement().is_some(),
                vector["payload"]["pageview_id"].is_string(),
                "{id}: the pair makes the signal, the name does not"
            );
        } else {
            let error = result.expect_err(&format!("{id} must be refused"));
            assert_eq!(error.code, "invalid_payload", "{id}");
        }
    }
}
#[test]
fn an_engaged_time_written_as_a_whole_float_is_the_same_integer() {
    let document = load("vectors/engagement.json");
    let validator = EventValidator::new().expect("validator");
    let mut payload = document["vectors"][0]["payload"].clone();
    payload["engaged_ms"] = serde_json::json!(30_000.0);
    let event = validator
        .validate(&payload.to_string(), SourceClass::PublicBrowser)
        .expect("a whole float");
    assert_eq!(event.engaged_ms, Some(30_000));
}
fn fingerprint_document(name: &str) {
    let document = load(name);
    let key = secrecy::SecretSlice::from(hex(document["hmac_key_hex"]
        .as_str()
        .expect("valid fixture value")));
    let validator = EventValidator::new().expect("valid fixture value");
    let mut tags = BTreeMap::new();
    for vector in document["vectors"].as_array().expect("valid fixture value") {
        let result = fingerprint_result(vector, &key, &validator);
        tags.insert(
            vector["id"]
                .as_str()
                .expect("valid fixture value")
                .to_owned(),
            result,
        );
    }
    for vector in document["vectors"].as_array().expect("valid fixture value") {
        relation(&tags, &vector["id"], &vector["relation"]);
    }
    assert_eq!(
        tags.len(),
        document["vectors"]
            .as_array()
            .expect("valid fixture value")
            .len()
    );
    eprintln!("{name}: {} cases; exclusions: none", tags.len());
}
fn fingerprint_result(
    vector: &serde_json::Value,
    key: &secrecy::SecretSlice<u8>,
    validator: &EventValidator,
) -> String {
    let source = source(&vector["context"]["source_class"]);
    let event = validator
        .validate(&vector["payload"].to_string(), source)
        .expect("valid fixture value");
    let stage1 = stage_one(&event).expect("valid fixture value");
    let object = fingerprint_object(
        &event,
        &stage1,
        vector["context"]["environment_id"]
            .as_str()
            .expect("valid fixture value")
            .parse()
            .expect("valid fixture value"),
        source,
    )
    .expect("valid fixture value");
    assert_eq!(object, vector["stage1_fingerprint_object"]);
    assert_eq!(
        String::from_utf8(canonical_jcs(&object).expect("valid fixture value"))
            .expect("valid fixture value"),
        vector["canonical_jcs"]
    );
    let result = hex_text(&tag(key, &object).expect("valid fixture value"));
    assert_eq!(result, vector["fp_tag"]);
    result
}
#[test]
fn business_key_and_jcs_number_vectors() {
    let document = load("vectors/fingerprint.json");
    let key = secrecy::SecretSlice::from(hex(document["hmac_key_hex"]
        .as_str()
        .expect("valid fixture value")));
    for vector in document["bk_vectors"]
        .as_array()
        .expect("valid fixture value")
    {
        let object = &vector["object"];
        assert_eq!(
            business_object(
                object["env"]
                    .as_str()
                    .expect("valid fixture value")
                    .parse()
                    .expect("valid fixture value"),
                object["name"].as_str().expect("valid fixture value"),
                object["business_key"]
                    .as_str()
                    .expect("valid fixture value")
            ),
            *object
        );
        assert_eq!(
            String::from_utf8(canonical_jcs(object).expect("valid fixture value"))
                .expect("valid fixture value"),
            vector["canonical_jcs"]
        );
        assert_eq!(
            hex_text(&tag(&key, object).expect("valid fixture value")),
            vector["bk_tag"]
        );
    }
}
#[test]
fn all_jcs_number_vectors() {
    let document = load("vectors/fingerprint.json");
    for pair in document["jcs_number_vectors"]
        .as_array()
        .expect("valid fixture value")
    {
        assert_eq!(
            String::from_utf8(canonical_jcs(&pair[0]).expect("valid fixture value"))
                .expect("valid fixture value"),
            pair[1]
        );
    }
}
#[test]
fn all_visitor_vectors_and_relations() {
    let document = load("vectors/visitor.json");
    let salt = secrecy::SecretSlice::from(hex(document["salt_hex"]
        .as_str()
        .expect("valid fixture value")));
    let project = document["project_id"]
        .as_str()
        .expect("valid fixture value")
        .parse()
        .expect("valid fixture value");
    let mut tags = BTreeMap::new();
    for vector in document["vectors"].as_array().expect("valid fixture value") {
        let result = visitor_id(
            &salt,
            project,
            vector["environment_id"]
                .as_str()
                .expect("valid fixture value")
                .parse()
                .expect("valid fixture value"),
            vector["ip"]
                .as_str()
                .map(|ip| ip.parse().expect("valid fixture value")),
            vector["user_agent"].as_str(),
            SourceClass::PublicBrowser,
        )
        .expect("valid fixture value")
        .expect("valid fixture value");
        assert_eq!(result.to_string(), vector["visitor_id"]);
        assert_eq!(format!("{result:016x}"), vector["visitor_id_hex"]);
        tags.insert(
            vector["id"]
                .as_str()
                .expect("valid fixture value")
                .to_owned(),
            result.to_string(),
        );
    }
    for vector in document["vectors"].as_array().expect("valid fixture value") {
        relation(&tags, &vector["id"], &vector["relation"]);
    }
    assert_eq!(
        tags.len(),
        document["vectors"]
            .as_array()
            .expect("valid fixture value")
            .len()
    );
}
#[test]
fn all_identifier_vectors() {
    let document = load("vectors/ids.json");
    let mut tested = 0;
    for vector in document["public_ids"]
        .as_array()
        .expect("valid fixture value")
    {
        let result = normalize_public(
            vector["input"].as_str().expect("valid fixture value"),
            vector["kind"].as_str().expect("valid fixture value"),
        );
        if vector["valid"] == true {
            assert_eq!(result.expect("valid fixture value"), vector["normalized"]);
        } else {
            assert_eq!(
                result.unwrap_err().code(),
                vector["reason"],
                "{}",
                vector["id"]
            );
        }
        if let Some(raw) = vector["bytes_hex"].as_str() {
            assert_eq!(
                encode_public(
                    vector["environment"].as_str().expect("valid fixture value"),
                    vector["kind"].as_str().expect("valid fixture value"),
                    &hex(raw).try_into().expect("valid fixture value")
                )
                .expect("valid fixture value"),
                vector["normalized"]
            );
        }
        tested += 1;
    }
    assert_eq!(
        tested,
        document["public_ids"]
            .as_array()
            .expect("valid fixture value")
            .len()
    );
}
#[test]
fn all_secret_key_vectors() {
    let document = load("vectors/ids.json");
    let mut tested = 0;
    for vector in document["secret_keys"]
        .as_array()
        .expect("valid fixture value")
    {
        let raw = vector["input"].as_str().expect("valid fixture value");
        let result = parse_backend(raw);
        assert_eq!(
            result.is_ok(),
            vector["valid"].as_bool().expect("valid fixture value")
        );
        if let Some(reason) = vector["reason"].as_str() {
            assert_eq!(result.as_ref().unwrap_err().code(), reason);
        }
        if let Some(bytes) = vector["bytes_hex"].as_str() {
            assert_eq!(
                result.as_ref().expect("valid key").bytes.expose_secret(),
                hex(bytes)
            );
        }
        if let Some(suffix) = vector["display_suffix"].as_str() {
            assert_eq!(result.as_ref().expect("valid key").display_suffix, suffix);
        }
        assert_eq!(valid_backend(raw), result.is_ok());
        assert!(!format!("{result:?}").contains(raw));
        tested += 1;
    }
    assert_eq!(
        tested,
        document["secret_keys"]
            .as_array()
            .expect("valid fixture value")
            .len()
    );
    eprintln!("secret keys: {tested}/5 cases; all declared expectations; exclusions: none");
}
#[test]
fn all_typeid_vectors() {
    let document = load("vectors/ids.json");
    let mut tested = 0;
    for vector in document["typeids"].as_array().expect("valid fixture value") {
        assert_eq!(
            parse_typeid(
                vector["typeid"].as_str().expect("valid fixture value"),
                vector["prefix"].as_str().expect("valid fixture value")
            )
            .expect("valid fixture value")
            .to_string(),
            vector["uuid"]
        );
        tested += 1;
    }
    assert_eq!(
        tested,
        document["typeids"]
            .as_array()
            .expect("valid fixture value")
            .len()
    );
}
#[test]
fn all_channel_vectors() {
    let document = load("vectors/ids.json");
    let mut tested = 0;
    for vector in document["channels"]
        .as_array()
        .expect("valid fixture value")
    {
        let channel = match vector["channel"].as_str().expect("valid fixture value") {
            "pid" => Channel::Pid,
            "header" => Channel::Header,
            "bearer" => Channel::Bearer,
            _ => panic!("unknown channel"),
        };
        let outcome = check_channel(
            channel,
            vector["input"].as_str().expect("valid fixture value"),
        );
        assert_eq!(outcome.code(), vector["outcome"], "{}", vector["id"]);
        assert_eq!(
            serde_json::to_value(outcome.http_status()).expect("valid fixture value"),
            vector["http_status"]
        );
        tested += 1;
    }
    assert_eq!(
        tested,
        document["channels"]
            .as_array()
            .expect("valid fixture value")
            .len()
    );
}

use serde_json::json;

use super::*;

const ID: &str = "01936b2e-1a2b-7c3d-8e4f-5a6b7c8d9e0f";

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap()
}

#[test]
fn a_prompt_is_read_with_its_joined_text_and_the_staged_verb_its_action_becomes() {
    let cases = [
        ("autoPrompt", json!({ "kind": "auto" })),
        ("queuePrompt", json!({ "kind": "queue" })),
        (
            "explicitSteer",
            json!({ "kind": "explicitSteer", "targetTurnId": "turn-1" }),
        ),
        (
            "explicitStart",
            json!({ "kind": "explicitStart", "expectedIdleState": { "historyId": "h" } }),
        ),
    ];
    for (verb, staged) in cases {
        let request = object(json!({
            "requestId": ID,
            "expiresAtMs": 5,
            "action": {
                "kind": verb,
                "parts": [{ "kind": "text", "text": "héllo " }, { "kind": "text", "text": "world" }],
                "settings": { "model": "m" },
                "targetTurnId": "turn-1",
                "expectedIdleState": { "historyId": "h" },
            },
        }));

        let read = read_command_request(&request).unwrap();

        let DrivingKind::Prompt(prompt) = read.kind else {
            panic!("{verb} is a prompt");
        };
        assert_eq!(prompt.text.as_deref(), Some("héllo world"), "{verb}");
        assert_eq!(prompt.staged_verb, staged, "{verb}");
        assert_eq!(read.command_id.hyphenated().to_string(), ID);
        assert_eq!(
            serde_json::from_slice::<Value>(&read.inline_arguments).unwrap(),
            Value::Object(request),
            "the request goes up as the screen wrote it"
        );
    }
}

#[test]
fn a_stop_and_other_actions_are_told_apart_and_an_image_has_no_composer_text() {
    let stop = object(
        json!({ "requestId": ID, "action": { "kind": "interruptTurn", "targetTurnId": "t" } }),
    );
    let rename =
        object(json!({ "requestId": ID, "action": { "kind": "renameSession", "title": "x" } }));
    let image = object(json!({
        "requestId": ID,
        "action": { "kind": "queuePrompt", "parts": [{ "kind": "image", "uri": "u" }] },
    }));

    assert_eq!(
        read_command_request(&stop).unwrap().kind,
        DrivingKind::Interrupt
    );
    assert_eq!(
        read_command_request(&rename).unwrap().kind,
        DrivingKind::Other
    );
    let DrivingKind::Prompt(prompt) = read_command_request(&image).unwrap().kind else {
        panic!("still a prompt");
    };
    assert_eq!(prompt.text, None);
    for size in [1, 384 * 1024 + 1] {
        assert_eq!(
            prompt.delivery(size, true),
            Err(CommandNotTakenReason::BadRequest)
        );
    }
}

#[test]
fn a_request_without_a_lowercase_uuid_id_an_action_or_naming_an_owned_field_is_refused() {
    let action = json!({ "kind": "renameSession", "title": "x" });
    let cases = [
        (
            json!({ "action": action }),
            DrivingRequestRefusal::NoRequestId,
        ),
        (
            json!({ "requestId": ID.to_uppercase(), "action": action }),
            DrivingRequestRefusal::NoRequestId,
        ),
        (json!({ "requestId": ID }), DrivingRequestRefusal::NoAction),
        (
            json!({ "requestId": ID, "action": action, "address": {} }),
            DrivingRequestRefusal::OwnedField,
        ),
        (
            json!({ "requestId": ID, "action": action, "readVersion": 1 }),
            DrivingRequestRefusal::OwnedField,
        ),
    ];
    for (request, refusal) in cases {
        assert_eq!(
            read_command_request(&object(request.clone())),
            Err(refusal),
            "{request}"
        );
    }
}

#[test]
fn the_same_request_has_the_same_digest_and_another_request_another() {
    let first =
        object(json!({ "requestId": ID, "action": { "kind": "renameSession", "title": "a" } }));
    let other =
        object(json!({ "requestId": ID, "action": { "kind": "renameSession", "title": "b" } }));

    let digest = |request| read_command_request(&request).unwrap().fingerprint;

    assert_eq!(digest(first.clone()), digest(first.clone()));
    assert_ne!(digest(first), digest(other));
}

#[test]
fn a_stage_manifest_names_the_bodys_length_hash_verb_and_the_requests_own_fields() {
    let request = object(json!({
        "requestId": ID,
        "expiresAtMs": 1_800_000_000_000_u64,
        "senderSequence": 3,
        "action": { "kind": "queuePrompt", "parts": [{ "kind": "text", "text": "abc" }], "settings": {} },
    }));
    let DrivingKind::Prompt(prompt) = read_command_request(&request).unwrap().kind else {
        panic!("a prompt");
    };

    let manifest: Value = serde_json::from_slice(&stage_manifest(&request, &prompt)).unwrap();

    assert_eq!(
        manifest,
        json!({
            "requestId": ID,
            "expiresAtMs": 1_800_000_000_000_u64,
            "senderSequence": 3,
            "verb": { "kind": "queue" },
            "settings": {},
            "encodedLen": 3,
            "sha256Hex": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "mediaType": "text/plain",
            "name": "prompt.txt",
            "isText": true,
        })
    );
}

#[test]
fn mixed_prompt_restores_only_text_and_preserves_every_part_for_staging() {
    let parts = json!([{"kind":"text","text":"a"},{"kind":"attachment","attachmentId":"01938a3e-7c2d-7a11-8b22-334455667743"},{"kind":"text","text":"中"}]);
    let request = object(json!({"requestId":ID,"action":{"kind":"autoPrompt","parts":parts}}));
    let DrivingKind::Prompt(prompt) = read_command_request(&request).unwrap().kind else {
        panic!("prompt")
    };
    assert_eq!(prompt.text.as_deref(), Some("a中"));
    assert_eq!(
        json!(prompt.attachments),
        json!(["01938a3e-7c2d-7a11-8b22-334455667743"])
    );
    assert_eq!(
        prompt.delivery(384 * 1024, false),
        Err(CommandNotTakenReason::BadRequest)
    );
    assert_eq!(
        prompt.delivery(384 * 1024, true),
        Ok(PromptDelivery::Inline)
    );
    assert_eq!(
        prompt.delivery(384 * 1024 + 1, true),
        Ok(PromptDelivery::Staged)
    );
}

#[test]
fn malformed_parts_cannot_become_an_empty_or_truncated_stage() {
    for parts in [
        json!([{"kind":"futurePart","path":"file"}]),
        json!([{"kind":"attachment","attachmentId":"bad"}]),
        Value::Null,
        json!([{}]),
        json!([{"kind":"text","text":1}]),
        json!([{"kind":"text","text":"a"},{"kind":"text"}]),
    ] {
        let request = object(json!({"requestId":ID,"action":{"kind":"autoPrompt","parts":parts}}));
        assert_eq!(
            read_command_request(&request),
            Err(DrivingRequestRefusal::InvalidParts)
        );
    }
}

#[test]
fn r60_stage_digest_matches_known_answer() {
    assert_eq!(
        super::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

//! R50. The encoded request chooses delivery, the actual staged bytes determine its digest.
use super::{
    CommandNotTakenReason, DrivingKind, PromptDelivery, StagedPromptBody, read_command_request,
    stage_manifest,
};
use agentstudio_link_core::StagePiecePlan;
use agentstudio_test_support::ReachTracker;
use hegel::generators as gs;
use serde_json::{Value, json};

const INLINE: usize = 384 * 1024;

#[test]
fn the_request_size_and_structured_permission_decide_delivery() {
    let mut reach = ReachTracker::new(&[
        "plain",
        "structured",
        "inline",
        "staged",
        "refused",
        "limit",
        "over",
    ]);
    hegel::hegel(|case| {
        let verb = [
            "autoPrompt",
            "explicitStart",
            "explicitSteer",
            "queuePrompt",
        ][case.draw(gs::integers::<usize>().max_value(3))];
        let mut text = case.draw(gs::text());
        let structured = case.draw(gs::booleans());
        let enabled = case.draw(gs::booleans());
        let mut parts = vec![json!({"kind":"text","text":text})];
        if structured {
            parts.push(match case.draw(gs::integers::<u8>().max_value(2)) {
                0 => json!({"kind":"skill","name":"code-review"}),
                1 => json!({"kind":"fileRef","path":"src/main.rs"}),
                _ => json!({"kind":"inlineAttachment","mediaType":"image/png","data":"YQ=="}),
            });
        }
        let mut input = json!({"requestId":"01938a3e-7c2d-7a11-8b22-334455667742","action":{"kind":verb,"parts":parts}});
        let base = input.to_string().len();
        let desired = match case.draw(gs::integers::<u8>().max_value(5)) {
            0 => base,
            1 => INLINE - 1,
            2 => INLINE,
            3 => INLINE + 1,
            4 => case.draw(gs::integers::<usize>().max_value(4 * 1024 * 1024)),
            _ => case.draw(gs::integers::<usize>()),
        };
        // Bound allocation here. Keep the entire 4 MiB request domain, including escaping.
        let size = desired.clamp(base, 4 * 1024 * 1024);
        text.push_str(&"x".repeat(size - base));
        input["action"]["parts"][0]["text"] = json!(text);
        let raw = input.as_object().unwrap();
        let read = read_command_request(raw).unwrap();
        assert_eq!(read.inline_arguments.len(), size);
        let DrivingKind::Prompt(prompt) = read.kind else {
            panic!("missing prompt")
        };
        let delivery = prompt.delivery(read.inline_arguments.len(), enabled);
        if structured && !enabled {
            assert_eq!(delivery, Err(CommandNotTakenReason::BadRequest));
            reach.mark("refused");
        } else if size <= INLINE {
            assert_eq!(delivery, Ok(PromptDelivery::Inline));
            reach.mark("inline");
        } else {
            assert_eq!(delivery, Ok(PromptDelivery::Staged));
            reach.mark("staged");
        }
        assert_eq!(
            matches!(prompt.staged_body, StagedPromptBody::StructuredParts(_)),
            structured
        );
        reach.mark(if structured { "structured" } else { "plain" });
        if size == INLINE {
            reach.mark("limit");
        }
        if size == INLINE + 1 {
            reach.mark("over");
        }
    });
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

#[test]
fn manifest_identifies_the_exact_ordered_body_across_utf8_cuts() {
    let mut reach = ReachTracker::new(&["plain", "structured", "multiple pieces", "unicode"]);
    hegel::hegel(|case| {
        let prefix = case.draw(gs::text());
        let mut parts = vec![json!({"kind":"text","text":prefix})];
        let structured = case.draw(gs::booleans());
        if structured {
            parts.push(json!({"kind":"fileRef","path":case.draw(gs::text())}));
        }
        let tail = "界🙂".repeat(case.draw(gs::integers::<usize>().max_value(6000)));
        parts.push(json!({"kind":"text","text":tail}));
        let request = json!({"requestId":"01938a3e-7c2d-7a11-8b22-334455667742","action":{"kind":"autoPrompt","parts":parts}});
        let raw = request.as_object().unwrap();
        let DrivingKind::Prompt(prompt) = read_command_request(raw).unwrap().kind else {
            panic!("prompt")
        };
        let manifest: Value = serde_json::from_slice(&stage_manifest(raw, &prompt)).unwrap();
        let body = prompt.staged_body.content();
        let text = format!("{prefix}{tail}");
        assert_eq!(prompt.text.as_deref(), Some(text.as_str()));
        if structured {
            assert_eq!(serde_json::from_str::<Vec<Value>>(body).unwrap(), parts);
            assert_eq!(body, request["action"]["parts"].to_string());
            assert_eq!(
                manifest["mediaType"],
                "application/vnd.switchboard.prompt+json"
            );
            assert_eq!(manifest["name"], "prompt-parts.json");
        } else {
            assert_eq!(body, text);
            assert_eq!(manifest["mediaType"], "text/plain");
            assert_eq!(manifest["name"], "prompt.txt");
        }
        assert_eq!(manifest["isText"], !structured);
        let plan = StagePiecePlan::for_text(body);
        let mut hash = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        let mut offset = 0;
        while let Some(len) = plan.piece_at(offset) {
            assert!((1..=16384).contains(&len));
            let piece = body
                .get(offset..offset + len)
                .expect("each piece must be valid UTF-8");
            hash.update(piece.as_bytes());
            offset += len;
        }
        let expected: String = hash
            .finish()
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(offset, body.len());
        assert_eq!(manifest["encodedLen"], offset);
        assert_eq!(manifest["sha256Hex"], expected);
        reach.mark(if structured { "structured" } else { "plain" });
        if offset > 16384 {
            reach.mark("multiple pieces");
        }
        if !body.is_ascii() {
            reach.mark("unicode");
        }
    });
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

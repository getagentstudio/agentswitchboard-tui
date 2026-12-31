//! Compare the settings calls of successive drafts with a user's last explicit choice.
use crate::{
    opencode_transport::tests::{open, send, setup_with_backend},
    session_settings::tests::driver,
};
use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, TestCase, generators as draw};
use serde_json::json;

const EFFORTS: [&str; 3] = ["high", "low", "default"];
const LABELS: [&str; 10] = [
    "open",
    "effort",
    "default",
    "model",
    "mode",
    "send",
    "refusal",
    "report",
    "no effort",
    "send default",
];

fn variant(effort: &str) -> Option<&str> {
    (effort != "default").then_some(effort)
}

async fn sequence(case: TestCase, reach: &mut ReachTracker, counts: &mut [usize; 10]) {
    let mut fixture = driver();
    let caps = fixture.catalog.as_mut().unwrap();
    let efforts = EFFORTS.map(str::to_owned);
    caps.models[0].efforts = efforts.to_vec();
    let mut other = caps.models[0].clone();
    other.id = "b".into();
    caps.models.push(other);
    let mut reported = EFFORTS[case.draw(draw::integers::<usize>().max_value(2))];
    caps.current.effort = Some(reported.into());
    let (transport, backend) = setup_with_backend(fixture);
    open(&transport).await;
    let target = transport.lock().focused.clone().unwrap();
    let mut model = "a";
    let mut agent = "Claude · Code";
    let mut picked = None;
    let mut shown = variant(reported);
    let observe = |model, agent, value| {
        transport.composer_model("ses_demo", "claude", agent, model);
        transport.draft_variant("ses_demo", "claude", model, agent, &efforts, value)
    };
    assert_eq!(observe(model, agent, shown).as_deref(), shown);
    let mut reached = [false; 10];
    reached[0] = true;
    let steps = case.draw(draw::integers::<usize>().max_value(24));
    for index in 0..=steps {
        let step = if index == steps {
            5
        } else {
            case.draw(draw::integers::<usize>().max_value(7))
        };
        let local;
        match step {
            0 => {
                transport.show_home();
                open(&transport).await;
                model = "a";
                agent = "Claude · Code";
                picked = None;
                local = variant(reported);
            }
            1 | 2 => {
                let choice = if step == 2 {
                    "default"
                } else if case.draw(draw::booleans()) {
                    "high"
                } else {
                    "low"
                };
                if variant(choice) != shown {
                    picked = Some(choice);
                    transport.pick_effort(Some("ses_demo"), "claude", variant(choice));
                }
                local = variant(choice);
            }
            3 | 4 => {
                if step == 3 {
                    model = if model == "a" { "b" } else { "a" };
                    transport.pick_model(Some("ses_demo"), "claude", model, model);
                } else {
                    agent = if agent == "Claude · Code" {
                        "Claude · Plan"
                    } else {
                        "Claude · Code"
                    };
                    transport.pick_mode("ses_demo", agent);
                }
                // A model preference can be empty or an unrelated saved value.
                local = variant(EFFORTS[case.draw(draw::integers::<usize>().max_value(2))]);
            }
            7 => {
                reported = EFFORTS[case.draw(draw::integers::<usize>().max_value(2))];
                let mut report = backend.catalog.clone().unwrap();
                report.current.effort = Some(reported.into());
                *backend.catalog_override.lock().unwrap() = Some(report);
                transport.refresh_picker(Some(target.clone())).await;
                local = variant(picked.unwrap_or(reported));
            }
            _ => {
                let effort = picked.take().filter(|e| *e != reported);
                let changed_model = (model != "a").then_some(model);
                let mode = (agent == "Claude · Plan").then_some("plan");
                let changed = effort.is_some() || mode.is_some() || changed_model.is_some();
                let refuse = step == 6 && changed;
                if refuse {
                    let setting = if effort.is_some() {
                        "effort"
                    } else if mode.is_some() {
                        "mode"
                    } else {
                        "model"
                    };
                    *backend.settings_reply.lock().unwrap() = Some(
                        json!({"current":{"model":"a","mode":"code","effort":reported},"applied":{},"refused":{"setting":setting,"reason":"agentRefused","detail":""}}),
                    );
                }
                let mode_reply = send(
                    &transport,
                    "session/ses_demo/agent",
                    Some(json!({"agent":agent})),
                )
                .await;
                assert_eq!(mode_reply.status, 204);
                let reply = send(
                    &transport,
                    "session/ses_demo/model",
                    Some(json!({"model":{"providerID":"claude","id":model,"variant":shown}})),
                )
                .await;
                assert_eq!(reply.status, if refuse { 400 } else { 204 });
                let expected = changed.then(|| ClientTool::SessionSettingsChange {
                    target: target.clone(),
                    model: changed_model.map(str::to_owned),
                    mode: mode.map(str::to_owned),
                    effort: effort.map(str::to_owned),
                });
                assert_eq!(
                    backend.tools.lock().unwrap().drain(..).collect::<Vec<_>>(),
                    expected.into_iter().collect::<Vec<_>>()
                );
                reached[8] |= changed && effort.is_none();
                reached[9] |= effort == Some("default");
                reached[6] |= refuse;
                // On either outcome the fixture's next catalog is authoritative.
                model = "a";
                agent = "Claude · Code";
                local = variant(reported);
            }
        }
        shown = variant(picked.unwrap_or(reported));
        assert_eq!(
            observe(model, agent, local).as_deref(),
            shown,
            "step {index} ({step})"
        );
        if step != 6 {
            reached[step] = true;
        }
    }
    for (index, hit) in reached.into_iter().enumerate() {
        if hit {
            reach.mark(LABELS[index]);
            counts[index] += 1;
        }
    }
}

#[test]
fn only_the_last_pick_changes_effort_on_send() {
    let mut reach = ReachTracker::new(&LABELS);
    let mut counts = [0; 10];
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    Hegel::new(|case| runtime.block_on(sequence(case, &mut reach, &mut counts)))
        .settings(campaign_settings("effort drafts", 1000))
        .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
    assert!(counts.iter().all(|count| *count >= 10), "{counts:?}");
}

#[tokio::test]
async fn versioned_model_accepts_only_shared_effort_changes() {
    let mut fixture = driver();
    let caps = fixture.catalog.as_mut().unwrap();
    let version = "claude-opus-5-6";
    caps.current.model = Some(version.into());
    caps.current.effort = Some("high".into());
    caps.models = serde_json::from_value(json!([
        {"id":"sonnet","name":"Sonnet","efforts":["low","medium","high"]},
        {"id":"opus","name":"Opus","efforts":["low","max"]}
    ]))
    .unwrap();
    let (transport, backend) = setup_with_backend(fixture);
    open(&transport).await;
    let offered = ["low".to_owned(), "high".to_owned()];
    let display = || {
        transport.draft_variant(
            "ses_demo",
            "claude",
            version,
            "Claude · Code",
            &offered,
            None,
        )
    };
    assert_eq!(display().as_deref(), Some("high"));
    for (model, effort) in [
        ("unknown", "low"),
        (version, "medium"),
        (version, "max"),
        (version, "low"),
    ] {
        transport.pick_effort(Some("ses_demo"), "claude", Some(effort));
        if model == version && effort == "low" {
            assert_eq!(display().as_deref(), Some("low"));
        }
        let body = json!({"model":{"providerID":"claude","id":model,"variant":effort}});
        assert_eq!(
            send(&transport, "session/ses_demo/model", Some(body))
                .await
                .status,
            204
        );
        let calls = backend.tools.lock().unwrap();
        if model == version && effort == "low" {
            assert!(
                matches!(calls.as_slice(),[ClientTool::SessionSettingsChange{model:None,effort:Some(value),..}] if value=="low")
            );
        } else {
            assert!(calls.is_empty(), "{model} {effort}");
        }
    }
}

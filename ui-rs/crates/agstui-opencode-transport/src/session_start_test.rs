use super::*;

#[path = "submission/first_prompt_test.rs"]
mod first_prompt;

#[tokio::test]
async fn starting_codex_is_distinct_from_opening_an_existing_chat() {
    let (transport, backend) = crate::opencode_transport::tests::setup();
    let input = serde_json::from_value(
        json!({"id":"local","agent":"Codex · Auto","model":{"providerID":"codex","id":"default"}}),
    )
    .unwrap();
    let options = serde_json::from_value(json!({
        "agents":[{"agentProgram":"codex","endpoint":{"serviceId":"00000000-0000-4000-8000-000000000001","endpointId":"codex-local"},"modes":[],"models":[],"catalogue":"none"}],
        "folders":["/demo"],"foldersTruncated":false
    })).unwrap();
    let response = transport
        .start_request(&input, "m".into(), "w".into(), None, &options)
        .unwrap_err();
    let body: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(
        body["message"],
        "Codex sessions can't be started from here yet."
    );
    assert!(backend.starts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pending_start_notices_belong_to_one_subscription_and_the_same_focus() {
    use crate::{
        opencode_transport::tests::{event, open, send, setup_with_backend},
        route_backend::Backend,
    };
    for leave in [false, true] {
        let (client, peer) = setup_with_backend(Backend {
            create_child: true,
            ..crate::session_settings::tests::driver()
        });
        open(&client).await;
        client.show_home();
        let reads = peer.directory_reads.load(Ordering::SeqCst);
        let create = json!({"id":"ses_local","agent":"Claude · Code","model":{"providerID":"claude","id":"a"}});
        assert_eq!(send(&client, "session", Some(create)).await.status, 200);
        let first = send(
            &client,
            "session/ses_local/prompt",
            Some(json!({"text":"first"})),
        )
        .await;
        assert_eq!(first.status, 200);
        assert_eq!(peer.directory_reads.load(Ordering::SeqCst), reads);
        assert!(matches!(
            client.lock().selection.provisional,
            Some(ProvisionalTab::AwaitingEvents(_))
        ));
        if leave {
            client.show_home();
            assert!(client.lock().selection.provisional.is_none());
        }
        let mut stream = send(&client, "event", None).await;
        event(&mut stream, "server.connected").await;
        if !leave {
            let created = event(&mut stream, "session.created").await;
            assert_eq!(created["data"]["sessionID"], "ses_1");
            let ready = event(&mut stream, "switchboard.start.ready").await;
            assert_eq!(ready["data"]["alias"], "ses_local");
            assert_eq!(ready["data"]["sessionID"], "ses_1");
        }
        assert!(client.subscribe_start().1.is_none());
        assert!(client.lock().selection.provisional.is_none());
        assert_eq!(peer.commands.lock().unwrap().len(), 1);
        assert_eq!(peer.starts.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn queued_admission_resolves_after_the_tab_changes_id() {
    use crate::{
        opencode_transport::tests::{open, send, setup_with_backend},
        route_backend::Backend,
    };
    let (client, peer) = setup_with_backend(Backend {
        create_child: true,
        ..crate::session_settings::tests::driver()
    });
    open(&client).await;
    client.show_home();
    let create =
        json!({"id":"ses_local","agent":"Claude · Code","model":{"providerID":"claude","id":"a"}});
    assert_eq!(send(&client, "session", Some(create)).await.status, 200);
    let queued = send(
        &client,
        "session/ses_local/prompt",
        Some(json!({"text":"second","id":"msg_second"})),
    );
    assert_eq!(
        send(
            &client,
            "session/ses_local/prompt",
            Some(json!({"text":"first"}))
        )
        .await
        .status,
        200
    );
    assert!(client.complete_navigation("ses_1"));
    assert!(!client.is_starting("ses_local"));
    assert_eq!(queued.await.status, 200);
    client.show_home();
    assert!(client.open_session("ses_demo").await);
    assert_eq!(
        send(
            &client,
            "session/ses_local/prompt",
            Some(json!({"text":"stale"}))
        )
        .await
        .status,
        409
    );
    let commands = peer.commands.lock().unwrap();
    assert_eq!(commands.len(), 2);
    assert!(
        commands
            .iter()
            .all(|command| command.target.session_id == "ses_1")
    );
}

#[tokio::test]
async fn recovery_unknown_start_returns_continuation() {
    use crate::opencode_transport::tests::{open, send, setup_with_backend};
    let (t, peer) = setup_with_backend(crate::session_settings::tests::driver());
    open(&t).await;
    t.show_home();
    t.defer_chat_typing("local", "first".into(), " second".into());
    let body =
        json!({"id":"local","agent":"Claude · Code","model":{"providerID":"claude","id":"a"}});
    assert_eq!(send(&t, "session", Some(body)).await.status, 400);
    assert_eq!(peer.starts.lock().unwrap().len(), 1);
    assert_eq!(t.waiting_writing(None).unwrap().text, " second");
}

use crate::{
    opencode_transport::tests::{send, setup_with_backend},
    route_backend::Backend,
    session_settings::tests::driver,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{ClientTool, client::AgentLoadState};
use serde_json::Value;
use std::sync::{Arc, atomic::Ordering};

#[derive(Clone, Copy, Debug)]
enum InitialCatalog {
    NotLoaded,
    ChangedFallback,
    Unavailable,
}

#[derive(Clone, Copy, Debug)]
struct HomeSelection {
    program: AgentProgram,
    label: &'static str,
    mode: &'static str,
    model: &'static str,
    name: &'static str,
}

const AGY_AUTO: HomeSelection = HomeSelection {
    program: AgentProgram::Antigravity,
    label: "Antigravity · Auto",
    mode: "auto",
    model: "gemini-hydrogen",
    name: "Gemini Hydrogen",
};
const AGY_PLAN: HomeSelection = HomeSelection {
    label: "Antigravity · Plan",
    mode: "plan",
    ..AGY_AUTO
};
const CLAUDE_AUTO: HomeSelection = HomeSelection {
    program: AgentProgram::Claude,
    label: "Claude · Auto",
    mode: "auto",
    model: "haiku",
    name: "Haiku 5.5",
};
const START_ALIAS: &str = "ses_local";
const AGENT_PATH: &str = "session/ses_local/agent";
const MODEL_PATH: &str = "session/ses_local/model";

impl HomeSelection {
    fn endpoint(self) -> &'static str {
        match self.program {
            AgentProgram::Claude => "claude-local",
            AgentProgram::Antigravity => "antigravity-local",
            AgentProgram::Codex | AgentProgram::Cursor => panic!("unexpected fixture"),
        }
    }
    fn model_ref(self) -> Value {
        json!({"providerID":self.program,"id":self.model})
    }
    fn options(self, changed: bool) -> Value {
        let mut modes = vec![json!({"id":"code","name":"Code"})];
        let mut models = vec![json!({"id":"another","name":"Another","efforts":["high"]})];
        if !changed {
            modes.push(json!({"id":"plan","name":"Plan"}));
            models.push(json!({"id":self.model,"name":self.name,"efforts":["high"]}));
        }
        json!({"agents":[{
            "agentProgram":self.program,"catalogue":"lastSeen",
            "endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":self.endpoint()},
            "modes":modes,"models":models
        }],"folders":["/demo"],"foldersTruncated":false})
    }

    async fn create(self, initial: InitialCatalog) -> (SwitchboardTransport, Arc<Backend>) {
        let mut backend = driver();
        backend.create_child = true;
        backend.endpoint_id = Some(self.endpoint());
        backend.start_options = Some(self.options(false));
        match initial {
            InitialCatalog::NotLoaded => {}
            InitialCatalog::ChangedFallback => {
                backend.release_focus = Some(tokio::sync::Notify::new())
            }
            InitialCatalog::Unavailable => backend.capability_ending = Some("unavailable"),
        }
        let caps = backend.catalog.as_mut().unwrap();
        caps.agent_program = self.program;
        caps.state = AgentLoadState::NotLoaded;
        caps.models.clear();
        caps.modes.clear();
        caps.current = Default::default();
        let (client, peer) = setup_with_backend(backend);
        assert!(client.refresh_sessions().await);
        let body = json!({"id":START_ALIAS,"agent":self.label,"model":self.model_ref()});
        {
            let mut creation = std::pin::pin!(send(&client, "session", Some(body)));
            if let Some(release) = &peer.release_focus {
                // A newer endpoint report replaces the Home cache after the
                // Router accepted creation, before focus and its first read.
                assert!(futures_util::poll!(&mut creation).is_pending());
                assert_eq!(peer.focus_calls.load(Ordering::SeqCst), 1);
                let replacement = serde_json::from_value(self.options(true)).unwrap();
                client.lock().selection.remember_options("m", &replacement);
                release.notify_one();
            }
            let response = creation.await;
            assert_eq!(response.status, 200, "{self:?} {initial:?} create");
        }
        assert_eq!(client.real_id(START_ALIAS).as_deref(), Some("ses_1"));
        assert_eq!(peer.catalog_reads.load(Ordering::SeqCst), 1);
        {
            let starts = peer.starts.lock().unwrap();
            assert_eq!(starts.len(), 1);
            let request = &starts[0];
            assert_eq!(json!(request.agent_program), json!(self.program));
            assert_eq!(request.endpoint.endpoint_id, self.endpoint());
            assert_eq!(request.mode, self.mode);
            assert_eq!(request.model.as_deref(), Some(self.model));
            assert_eq!(request.effort, None);
        }
        {
            let state = client.lock();
            match initial {
                InitialCatalog::Unavailable => assert!(state.selection.current.is_none()),
                InitialCatalog::NotLoaded | InitialCatalog::ChangedFallback => {
                    let (target, report) = state.selection.current.as_ref().unwrap();
                    assert_eq!(target.session_id, "ses_1");
                    assert_eq!(report.state, AgentLoadState::NotLoaded);
                    assert!(report.models.iter().any(|model| model.id == "another"));
                    assert_eq!(
                        report.models.iter().any(|model| model.id == self.model),
                        matches!(initial, InitialCatalog::NotLoaded)
                    );
                    assert_eq!(
                        report.modes.iter().any(|mode| mode.id == "plan"),
                        matches!(initial, InitialCatalog::NotLoaded)
                    );
                }
            }
        }
        (client, peer)
    }
}

#[tokio::test]
async fn home_start_echo_reaches_first_prompt_across_initial_catalogs() {
    let mut failures = vec![];
    for selection in [AGY_AUTO, AGY_PLAN, CLAUDE_AUTO] {
        for initial in [
            InitialCatalog::NotLoaded,
            InitialCatalog::ChangedFallback,
            InitialCatalog::Unavailable,
        ] {
            let (client, peer) = selection.create(initial).await;
            let agent = send(&client, AGENT_PATH, Some(json!({"agent":selection.label})))
                .await
                .status;
            let model = send(
                &client,
                MODEL_PATH,
                Some(json!({"model":selection.model_ref()})),
            )
            .await
            .status;
            let prompt = send(
                &client,
                "session/ses_local/prompt",
                Some(json!({"text":"first"})),
            )
            .await
            .status;
            let settings = peer
                .tools
                .lock()
                .unwrap()
                .iter()
                .filter(|tool| matches!(tool, ClientTool::SessionSettingsChange { .. }))
                .count();
            let commands = peer.commands.lock().unwrap();
            let submitted = matches!(commands.as_slice(),[command] if command.target.session_id=="ses_1"
                && command.target.endpoint.endpoint_id==selection.endpoint()
                && command.request["action"]["kind"]=="autoPrompt");
            let result = (agent, model, prompt, settings, submitted);
            eprintln!(
                "{selection:?} {initial:?} (agent, model, prompt, settings calls, submitted) = {result:?}"
            );
            if result != (204, 204, 200, 0, true) {
                failures.push((selection, initial, result));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[tokio::test]
async fn home_start_echo_is_limited_to_the_active_alias_until_the_first_prompt() {
    let (client, peer) = AGY_PLAN.create(InitialCatalog::Unavailable).await;
    let body = json!({"model":AGY_PLAN.model_ref()});
    assert_eq!(
        send(&client, "session/ses_1/model", Some(body.clone()))
            .await
            .status,
        501
    );
    assert_eq!(
        send(&client, MODEL_PATH, Some(body.clone())).await.status,
        204
    );
    let first = send(
        &client,
        "session/ses_local/prompt",
        Some(json!({"text":"first"})),
    )
    .await;
    assert_eq!(first.status, 200);
    assert_eq!(peer.commands.lock().unwrap().len(), 1);
    assert_eq!(
        send(&client, MODEL_PATH, Some(body.clone())).await.status,
        501
    );
    assert!(client.complete_navigation("ses_1"));
    assert_eq!(send(&client, MODEL_PATH, Some(body)).await.status, 501);
}

#[tokio::test]
async fn home_start_new_effort_requires_validation_even_with_the_same_model() {
    let (client, _) = CLAUDE_AUTO.create(InitialCatalog::Unavailable).await;
    client.pick_effort(Some(START_ALIAS), "claude", None);
    let body = json!({"model":CLAUDE_AUTO.model_ref()});
    assert_eq!(send(&client, MODEL_PATH, Some(body)).await.status, 501);
}

#[tokio::test]
async fn home_start_mismatched_echo_never_gets_the_created_selection_exemption() {
    for (path, body) in [
        (AGENT_PATH, json!({"agent":"Antigravity · Auto"})),
        (AGENT_PATH, json!({"agent":"Claude · Plan"})),
        (
            MODEL_PATH,
            json!({"model":{"providerID":"antigravity","id":"another"}}),
        ),
        (
            MODEL_PATH,
            json!({"model":{"providerID":"claude","id":"gemini-hydrogen"}}),
        ),
        (
            MODEL_PATH,
            json!({"model":{"providerID":"antigravity","id":"gemini-hydrogen","variant":"high"}}),
        ),
    ] {
        // With no capabilities, normal validation has no other source for
        // any of these values. Each differs in exactly one part of the echo.
        let (client, peer) = AGY_PLAN.create(InitialCatalog::Unavailable).await;
        let status = send(&client, path, Some(body.clone())).await.status;
        assert_eq!(status, 501, "{body}");
        assert!(
            peer.tools
                .lock()
                .unwrap()
                .iter()
                .all(|tool| matches!(tool, ClientTool::SessionStartOptions { .. }))
        );
    }
}

#[tokio::test]
async fn home_start_explicit_mode_pick_is_sent_even_when_model_echo_is_exact() {
    let (client, peer) = AGY_AUTO.create(InitialCatalog::NotLoaded).await;
    client.pick_mode(START_ALIAS, AGY_PLAN.label);
    assert_eq!(
        send(&client, AGENT_PATH, Some(json!({"agent":AGY_PLAN.label})))
            .await
            .status,
        204
    );
    assert_eq!(
        send(
            &client,
            MODEL_PATH,
            Some(json!({"model":AGY_AUTO.model_ref()}))
        )
        .await
        .status,
        204
    );
    let tools = peer.tools.lock().unwrap();
    assert!(
        matches!(tools.as_slice(),[
        ClientTool::SessionStartOptions{..},
        ClientTool::SessionSettingsChange{target,mode:Some(mode),model:None,effort:None}
    ] if target.session_id=="ses_1" && mode=="plan"),
        "{tools:?}"
    );
}

#[tokio::test]
async fn home_start_explicit_model_and_effort_follow_router_acceptance_or_refusal() {
    for refused in [false, true] {
        let (client, peer) = CLAUDE_AUTO.create(InitialCatalog::NotLoaded).await;
        client.pick_model(Some(START_ALIAS), "claude", "another", "Another");
        client.pick_effort(Some(START_ALIAS), "claude", Some("high"));
        *peer.settings_reply.lock().unwrap() = Some(if refused {
            json!({"applied":{},"current":{"mode":"auto","model":"haiku"},"refused":{"setting":"model","reason":"notOffered"}})
        } else {
            json!({"applied":{"model":"another","effort":"high"},"current":{"mode":"auto","model":"another","effort":"high"}})
        });
        let body = json!({"model":{"providerID":"claude","id":"another","variant":"high"}});
        let response = send(&client, MODEL_PATH, Some(body)).await;
        assert_eq!(response.status, if refused { 400 } else { 204 });
        let tools = peer.tools.lock().unwrap();
        assert!(
            matches!(tools.as_slice(),[
            ClientTool::SessionStartOptions{..},
            ClientTool::SessionSettingsChange{target,mode:None,model:Some(model),effort:Some(effort)}
        ] if target.session_id=="ses_1" && model=="another" && effort=="high"),
            "{tools:?}"
        );
    }
}

#[tokio::test]
async fn home_start_reselecting_the_original_model_checks_the_new_catalog() {
    let (client, peer) = AGY_PLAN.create(InitialCatalog::ChangedFallback).await;
    client.pick_model(
        Some(START_ALIAS),
        "antigravity",
        AGY_PLAN.model,
        AGY_PLAN.name,
    );
    let response = send(
        &client,
        MODEL_PATH,
        Some(json!({"model":AGY_PLAN.model_ref()})),
    )
    .await;
    assert_eq!(response.status, 400);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body["message"], words::setting(
        agentstudio_gateway_contract::session_commands_ext_wire::client::SettingReason::NotOffered,
        ""
    ));
    assert!(matches!(
        peer.tools.lock().unwrap().as_slice(),
        [ClientTool::SessionStartOptions { .. }]
    ));
}

#[cfg(test)]
#[path = "choices/admission_choices_test.rs"]
mod admission_choices;

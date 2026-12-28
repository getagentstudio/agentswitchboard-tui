//! Selection refusals and retry through the real editor and FD 3.
use super::relay_server::{self, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::App,
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{cell::Cell, os::unix::net::UnixStream, rc::Rc, sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Choice {
    Mode,
    AmbiguousAgent,
    Model,
    Effort,
    Default,
    OfferedDefault,
    ReportedDefault,
    Legacy,
}
struct Peer {
    choice: Choice,
    settings: usize,
    prompts: usize,
}
impl relay_server::Script for Peer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let effort = if self.choice == Choice::ReportedDefault
            || (self.choice == Choice::OfferedDefault && self.settings > 0)
        {
            "default"
        } else {
            "high"
        };
        let current = json!({"model":"sonnet-id","mode":"code","effort":effort});
        let all = ["default", "low", "medium", "high", "xhigh", "max"];
        let efforts = if self.choice == Choice::Default {
            &all[1..]
        } else {
            &all[..]
        };
        // Two distinct mode IDs have the same displayed name. The agent
        // switch must refuse before the model step can contact the Router.
        let mut modes = vec![
            json!({"id":"code","name":"Code"}),
            json!({"id":"plan","name":"Plan"}),
        ];
        if self.choice == Choice::AmbiguousAgent {
            modes.push(json!({"id":"other","name":"Plan"}));
        }
        match name {
            "session_approvals_list" => Some(json!({"status":"ready","items":[]})),
            "session_capabilities" if self.choice == Choice::Legacy => Some(
                json!({"status":"ready","capabilities":{"agentName":"Claude","agentVersion":"1","agentProgram":"claude","remoteWorkingDirectory":"/demo","supportsCreate":true,"supportsEffortInPrompt":true,"supportsSkills":false,"supportsSlashCommands":false,"supportsFileSearch":false,"supportsAttachments":false,"supportsStructuredStaging":false}}),
            ),
            "session_capabilities" => Some(
                json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/demo","current":current,
                "models":[{"id":"sonnet-id","name":"Sonnet 4","efforts":efforts},{"id":"opus-id","name":"Opus","efforts":efforts}],
                "modes":modes,"skills":[],"commands":[],
                "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}}),
            ),
            "session_settings_change" => {
                self.settings += 1;
                assert_eq!(self.settings, 1);
                if self.choice == Choice::OfferedDefault {
                    assert_eq!(args["effort"], "default");
                    assert!(args["model"].is_null());
                    return Some(
                        json!({"current":{"model":"sonnet-id","mode":"code","effort":"default"},"applied":{"effort":"default"}}),
                    );
                }
                let (field, value) = match self.choice {
                    Choice::Mode => ("mode", "plan"),
                    Choice::Model => ("model", "opus-id"),
                    Choice::Effort => ("effort", "low"),
                    _ => panic!("unexpected change"),
                };
                assert_eq!(args[field], value);
                Some(
                    json!({"current":current,"applied":{},"refused":{"setting":field,"reason":"agentRefused","detail":""}}),
                )
            }
            "session_command_submit" => {
                self.prompts += 1;
                assert_eq!(args["request"]["action"]["parts"][0]["text"], "go");
                Some(
                    json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":1}}),
                )
            }
            _ => None,
        }
    }
}

fn exercise(choice: Choice) {
    open_window(choice, false);
}

fn open_window(choice: Choice, reopen: bool) {
    let app = App::headless(Default::default()).unwrap();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut peer = Peer {
            choice,
            settings: 0,
            prompts: 0,
        };
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let observed = Rc::new(Cell::new(false));
    let done = observed.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: reopen.then(|| relay_server::SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let weak = tui.weak();
            let mut phase = usize::from(reopen);
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = weak.upgrade().unwrap();
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let ready = screen.contains("Claude · Code")
                    && screen.contains("Sonnet 4")
                    && screen.contains("high");
                let keys: &[&str] = match phase {
                    0 if screen.contains("Native test") => &["enter"],
                    1 if choice == Choice::Legacy && screen.contains("Native transcript") => {
                        phase += 1;
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("model.list", None);
                        });
                        return;
                    }
                    2 if choice == Choice::Legacy
                        && screen.contains("Restart Switchboard on this Mac") =>
                    {
                        &[]
                    }
                    1 if choice == Choice::ReportedDefault
                        && screen.contains("Claude · Code")
                        && screen.contains("Sonnet 4") =>
                    {
                        phase += 1;
                        cx.app().defer(move |_| {
                            assert_eq!(tui.local.variant(), None);
                            assert!(tui.local.variants().iter().any(|id| id == "default"));
                            tui.local.set_agent("Claude · Plan");
                            assert_eq!(tui.local.agent().unwrap().id.as_str(), "Claude · Plan");
                            let calls = Rc::new(Cell::new(0));
                            let count = calls.clone();
                            let _listener = tui.local.subscribe(move || count.set(count.get() + 1));
                            tui.local.set_variant(Some("low"));
                            assert_eq!(tui.local.variant().as_deref(), Some("low"));
                            tui.local.set_variant(None);
                            tui.local.set_variant(None);
                            assert_eq!(tui.local.variant(), None);
                            assert_eq!(calls.get(), 3);
                            let mut model = tui.local.current().unwrap();
                            model.model_id = "opus-id".into();
                            tui.local.set(&model, false);
                            assert_eq!(tui.local.current().unwrap(), model);
                            assert_eq!(tui.local.variant(), None);
                        });
                        return;
                    }
                    2 if choice == Choice::ReportedDefault
                        && screen.contains("Claude · Plan")
                        && screen.contains("Opus") =>
                    {
                        &[]
                    }
                    1 if ready => {
                        phase += 1;
                        cx.app().defer(move |_| match choice {
                            Choice::Mode | Choice::AmbiguousAgent => {
                                tui.local.set_agent("Claude · Plan")
                            }
                            Choice::Effort => tui.local.set_variant(Some("low")),
                            Choice::Model => {
                                let mut model = tui.local.current().unwrap();
                                model.model_id = "opus-id".into();
                                tui.local.set(&model, false);
                            }
                            Choice::Default | Choice::OfferedDefault => {
                                assert_eq!(tui.local.variant().as_deref(), Some("high"));
                                tui.keymap.dispatch("variant.list", None);
                            }
                            Choice::ReportedDefault => {
                                panic!("default effort unexpectedly shown as high")
                            }
                            Choice::Legacy => panic!("legacy gateway offered a model"),
                        });
                        return;
                    }
                    2 if matches!(choice, Choice::Default | Choice::OfferedDefault)
                        && screen.contains("Select variant")
                        && screen.contains("Default") =>
                    {
                        &["up", "up", "up", "enter"]
                    }
                    3 if matches!(choice, Choice::Default | Choice::OfferedDefault)
                        && !tui.dialogs.is_open() =>
                    {
                        assert_eq!(
                            tui.local.variant().as_deref(),
                            (choice == Choice::Default).then_some("high")
                        );
                        &["g", "o", "enter"]
                    }
                    4 if matches!(choice, Choice::Default | Choice::OfferedDefault)
                        && screen.contains("Ready") =>
                    {
                        assert_eq!(
                            screen.contains("high"),
                            choice == Choice::Default,
                            "{screen}"
                        );
                        println!("effort after picker: {screen}");
                        &[]
                    }
                    2 if screen.contains(match choice {
                        Choice::Mode | Choice::AmbiguousAgent => "Claude · Plan",
                        Choice::Model => "Opus",
                        Choice::Effort => "low",
                        Choice::Default | Choice::OfferedDefault => return,
                        Choice::ReportedDefault | Choice::Legacy => return,
                    }) =>
                    {
                        &["g", "o", "enter"]
                    }
                    3 if ready && screen.contains("Not changed") && screen.contains("go") => {
                        let message = tui.toasts.current().unwrap().message;
                        if choice == Choice::AmbiguousAgent {
                            assert_eq!(
                                message,
                                "This agent no longer offers that. The list is up to date now."
                            );
                        } else {
                            let kept = match choice {
                                Choice::Mode => "Code",
                                Choice::Model => "Sonnet 4",
                                _ => "high",
                            };
                            assert_eq!(
                                message,
                                format!(r#"The agent refused the change. It keeps "{kept}"."#)
                            );
                        }
                        &["enter"]
                    }
                    4 if !screen.contains("Not changed") && screen.contains("Ready") => &[],
                    _ => return,
                };
                phase += 1;
                if keys.is_empty() {
                    done.set(true);
                    cx.quit();
                    return;
                }
                cx.app().defer(move |cx| {
                    for key in keys {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                let frame = cx.app().capture().unwrap();
                for row in 0..frame.height {
                    eprintln!("{}", frame.row(row));
                }
                cx.quit()
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(
        observed.get(),
        "{choice:?}, {} changes, {} prompts",
        peer.settings,
        peer.prompts
    );
    assert_eq!(
        peer.settings,
        usize::from(!matches!(
            choice,
            Choice::Default | Choice::ReportedDefault | Choice::Legacy | Choice::AmbiguousAgent
        ))
    );
    assert_eq!(
        peer.prompts,
        usize::from(!matches!(choice, Choice::Legacy | Choice::ReportedDefault))
    );
}

#[test]
fn ambiguous_agent_reverts_before_retry() {
    exercise(Choice::AmbiguousAgent);
}
#[test]
fn mode_reverts_before_retry() {
    exercise(Choice::Mode);
}
#[test]
fn model_reverts_before_retry() {
    exercise(Choice::Model);
}
#[test]
fn effort_reverts_before_retry() {
    exercise(Choice::Effort);
}
#[test]
fn default_cannot_clear_existing_effort() {
    exercise(Choice::Default);
}
#[test]
fn original_gateway_capabilities_explain_restart() {
    exercise(Choice::Legacy);
}

#[test]
fn reported_default_survives_switching_agent_model_and_effort() {
    exercise(Choice::ReportedDefault);
}
#[test]
fn reported_default_survives_reopening() {
    open_window(Choice::ReportedDefault, true);
}

#[test]
fn high_to_offered_default_sends_one_change() {
    exercise(Choice::OfferedDefault);
}

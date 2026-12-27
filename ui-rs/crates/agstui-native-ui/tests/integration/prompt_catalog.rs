//! Submit from the actual composer, through FD 3. A rendered transcript alone
//! does not mean that the location has the catalogs needed for Enter.
use super::relay_server::{self, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::{App, AppProxy},
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug)]
enum Catalog {
    Loaded,
    Picker,
    FileHit,
    FolderHit,
    MissingFile,
    LegacyFiles,
    Model,
    Effort,
    Queued,
    Create,
    Decline,
    Empty,
    Codex,
    Older,
    Refused,
    Malformed,
    Late,
}
pub struct Scenario {
    catalog: Catalog,
    reads: usize,
    changed: bool,
    created: bool,
    sent: Vec<String>,
    proxy: AppProxy,
    hold_reply: bool,
}
fn endpoint() -> Value {
    json!({"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"})
}
struct Submitted;
impl relay_server::Script for Scenario {
    fn take_hold(&mut self) -> bool {
        std::mem::take(&mut self.hold_reply)
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "session_list" if self.created => Some(
                json!({"sessions":[{"sessionId":"ses_child","machineId":"desktop","title":"Created session","workspaceId":WORKSPACE,"endpoint":endpoint()}]}),
            ),
            "session_start_options"
                if matches!(self.catalog, Catalog::Create | Catalog::Decline) =>
            {
                Some(
                    json!({"agents":[{"agentProgram":"claude","endpoint":endpoint(),"modes":[],"models":[],"catalogue":"none"}],"folders":["/demo"],"foldersTruncated":false}),
                )
            }
            "session_create" if matches!(self.catalog, Catalog::Create | Catalog::Decline) => {
                assert_eq!(args["mode"], "auto");
                if matches!(self.catalog, Catalog::Decline) {
                    return Some(
                        json!({"status":"refused","reason":"creatorNotAllowed","detail":"Refused"}),
                    );
                }
                self.created = true;
                Some(
                    json!({"status":"created","target":{"endpoint":endpoint(),"sessionId":"ses_child"},"centralSessionId":args["operationId"],"providerEndpoint":endpoint()}),
                )
            }
            "session_start_options" if matches!(self.catalog, Catalog::Older) => {
                Some(json!({"kind":"olderRouter"}))
            }
            "session_start_options" if matches!(self.catalog, Catalog::Refused) => {
                Some(json!({"kind":"refused"}))
            }
            "session_approvals_list" => Some(json!({"status":"ready","items":[]})),
            "session_settings_change" => {
                assert!(self.sent.is_empty() && !self.changed);
                match self.catalog {
                    Catalog::Model => assert_eq!(args["model"], "opus"),
                    Catalog::Effort => assert_eq!(args["effort"], "high"),
                    _ => panic!("unexpected settings change"),
                }
                self.changed = true;
                let current = if matches!(self.catalog, Catalog::Model) {
                    json!({"model":"opus","mode":"code"})
                } else {
                    json!({"model":"sonnet","mode":"code","effort":"high"})
                };
                Some(json!({"current":current,"applied":current}))
            }
            "session_files_find" => {
                assert_eq!(args["target"]["sessionId"], relay_server::SESSION);
                assert_eq!(args["kind"], "any");
                assert_eq!(args["limit"], 20);
                if matches!(self.catalog, Catalog::LegacyFiles) {
                    return Some(json!({"kind":"olderRouter"}));
                }
                let entries = match args["query"].as_str()? {
                    "main" | "src/" => json!([{"path":"src/main.rs","kind":"file"}]),
                    "sr" => json!([{"path":"src","kind":"directory"}]),
                    _ => json!([]),
                };
                Some(json!({"entries":entries,"truncated":false}))
            }
            "session_capabilities" => {
                self.reads += 1;
                let mut caps = json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/workspace/demo","current":{"model":"sonnet","mode":"code"},"models":[{"id":"sonnet","name":"Sonnet","efforts":["high"]}],"modes":[{"id":"code","name":"code"},{"id":"plan","name":"plan"}],"skills":[{"name":"audit","description":"Audit code"}],"commands":[{"name":"review","description":"Review code"}],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},"can":{"changeSettings":{"yes":true},"attach":{"no":"agentCannot"},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}});
                match self.catalog {
                    Catalog::Model | Catalog::Effort => {
                        caps["models"] = json!([{"id":"sonnet","name":"Sonnet","efforts":["low","medium","high"]},{"id":"opus","name":"Opus","efforts":["medium","high"]}]);
                        if self.changed {
                            if matches!(self.catalog, Catalog::Effort) {
                                caps["current"]["effort"] = "high".into();
                            } else {
                                caps["current"]["model"] = "opus".into();
                            }
                        }
                    }
                    Catalog::Loaded
                    | Catalog::Picker
                    | Catalog::FileHit
                    | Catalog::FolderHit
                    | Catalog::MissingFile
                    | Catalog::Create
                    | Catalog::Decline
                    | Catalog::Queued => {}
                    Catalog::Late => self.hold_reply = true,
                    Catalog::Malformed => return Some(json!({"bad":true})),
                    Catalog::Refused => return Some(json!({"kind":"refused"})),
                    Catalog::LegacyFiles | Catalog::Older => {
                        return Some(json!({"kind":"olderRouter"}));
                    }
                    Catalog::Codex | Catalog::Empty => {
                        for k in ["modes", "models", "skills", "commands"] {
                            caps[k] = json!([]);
                        }
                        caps["current"] = json!({"mode":"code","model":"previous"});
                        if matches!(self.catalog, Catalog::Codex) {
                            caps["current"] = json!({});
                        }
                        if matches!(self.catalog, Catalog::Codex) {
                            caps["agentProgram"] = json!("codex");
                            caps["workingDirectory"] = Value::Null;
                        }
                    }
                }
                Some(caps)
            }
            "session_command_submit" => {
                if matches!(self.catalog, Catalog::Model | Catalog::Effort) {
                    assert!(self.changed, "prompt before choice");
                }
                let request = &args["request"];
                assert_eq!(
                    request["action"]["kind"],
                    if matches!(self.catalog, Catalog::Queued) {
                        "queuePrompt"
                    } else {
                        "autoPrompt"
                    }
                );
                if matches!(self.catalog, Catalog::FileHit | Catalog::FolderHit) {
                    assert_eq!(
                        request["action"]["parts"],
                        json!([{"kind":"text","text":"@src/main.rs check"}])
                    );
                }
                self.sent
                    .push(request["action"]["parts"][0]["text"].as_str()?.into());
                if self.created {
                    assert_eq!(args["target"]["sessionId"], "ses_child");
                } else {
                    assert!(self.proxy.send(Submitted).is_ok());
                }
                Some(
                    json!({"commandId":request["requestId"],"outcome":{"kind":"onRecord","receipt":1}}),
                )
            }
            _ => None,
        }
    }
}
fn submit(catalog: Catalog, input: &'static str, expected: &str) {
    let app = App::headless(Default::default()).unwrap();
    let (ui, relay) = UnixStream::pair().unwrap();
    let clock = Arc::new(ManualLinkClock::new());
    let mut scene = Scenario {
        catalog,
        reads: 0,
        changed: false,
        created: false,
        sent: Vec::new(),
        proxy: app.proxy(),
        hold_reply: false,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut scene));
        (scene.sent, scene.reads)
    });
    let mut first = true;
    app.on_message(move |cx, _: &Submitted| {
        if first && matches!(catalog, Catalog::Model | Catalog::Effort) {
            first = false;
            cx.app().defer(|cx| {
                for key in ["n", "e", "x", "t", "enter"] {
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                }
            });
        } else {
            cx.quit();
        }
    });
    let no_send = match catalog {
        Catalog::MissingFile => Some("No matching files"),
        Catalog::LegacyFiles => Some("is older"),
        _ => None,
    };
    let seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = seen.clone();
    let deadline = clock.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        clock,
        None,
        |tui| {
            let mut phase = 0;
            let window = tui.weak();
            tui.app.on_headless_frame(move |cx, frame| {
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                if phase == 2
                    && no_send.is_some_and(|reason| screen.contains(reason))
                    && screen.contains("@zzzz")
                {
                    seen.set(true);
                    cx.quit();
                    return;
                }
                let keys = match phase {
                    0 if screen.contains("Native test") => "\n",
                    1 if matches!(catalog, Catalog::Model | Catalog::Effort)
                        && screen.contains("Native transcript")
                        && screen.contains("Claude · Code") =>
                    {
                        phase += 1;
                        let tui = window.upgrade().unwrap();
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch(
                                if matches!(catalog, Catalog::Model) {
                                    "model.list"
                                } else {
                                    "variant.list"
                                },
                                None,
                            );
                        });
                        return;
                    }
                    1 if matches!(catalog, Catalog::Model | Catalog::Effort) => return,
                    2 if matches!(catalog, Catalog::Model)
                        && screen.contains("Search models")
                        && screen.contains("Opus") =>
                    {
                        assert!(!screen.contains("connect integration"));
                        "opus\n"
                    }
                    3 if matches!(catalog, Catalog::Model) && screen.contains("Select variant") => {
                        "\n"
                    }
                    4 if matches!(catalog, Catalog::Model)
                        && !screen.contains("Select variant")
                        && screen.contains("Opus") =>
                    {
                        input
                    }
                    2 if matches!(catalog, Catalog::Effort)
                        && screen.contains("Select variant") =>
                    {
                        "\x01\x01\x01\n"
                    }
                    3 if matches!(catalog, Catalog::Effort)
                        && !screen.contains("Select variant")
                        && screen.contains("high") =>
                    {
                        input
                    }
                    1 if matches!(catalog, Catalog::Picker)
                        && screen.contains("Native transcript") =>
                    {
                        phase += 1;
                        let tui = window.upgrade().unwrap();
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("agent.list", None);
                        });
                        return;
                    }
                    1 if matches!(catalog, Catalog::Older)
                        && screen.contains("Native transcript") =>
                    {
                        if !screen.contains("Codex · The agent's own choice") {
                            return;
                        }
                        assert!(!screen.contains("Gateway Switchboard"));
                        input
                    }
                    1 if matches!(catalog, Catalog::FileHit | Catalog::FolderHit)
                        && !screen.contains("Claude · Code") =>
                    {
                        return;
                    }
                    1 if screen.contains("Native transcript") => input,
                    2 if matches!(catalog, Catalog::FolderHit) && screen.contains("src") => "\t",
                    2 | 3
                        if matches!(catalog, Catalog::FileHit | Catalog::FolderHit)
                            && screen.contains("src/main.rs") =>
                    {
                        "\ncheck\n"
                    }
                    2 if matches!(catalog, Catalog::Picker) && screen.contains("Claude · Plan") => {
                        phase += 1;
                        cx.app().defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap()))
                        });
                        return;
                    }
                    3 if matches!(catalog, Catalog::Picker)
                        && !screen.contains("Search agents") =>
                    {
                        input
                    }
                    2 if input.starts_with('@') && screen.contains("Audit code") => "\ncheck\n",
                    _ => return,
                };
                phase += 1;
                let expire = matches!(catalog, Catalog::Late) && phase == 2;
                let deadline = deadline.clone();
                cx.app().defer(move |cx| {
                    for c in keys.chars() {
                        let key = match c {
                            '\n' => "enter".to_owned(),
                            '\t' => "tab".to_owned(),
                            '\x01' => "down".to_owned(),
                            '\x18' => "ctrl+x".to_owned(),
                            ' ' => "space".to_owned(),
                            ch => ch.to_string(),
                        };
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(&key).unwrap()));
                    }
                    // No capability reply is sent. The page and keystrokes
                    // must have arrived before the injected deadline expires.
                    if expire {
                        deadline.advance(agstui_driving_core::METADATA_CALL_BUDGET);
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                let frame = cx.app().capture().unwrap();
                for row in 0..frame.height {
                    eprintln!("{}", frame.row(row));
                }
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    let (sent, reads) = server.join().unwrap();
    if no_send.is_some() {
        assert!(sent.is_empty());
        assert!(observed.get());
        return;
    }
    if matches!(catalog, Catalog::Model | Catalog::Effort) {
        assert_eq!(sent, [expected, "next"]);
    } else {
        assert_eq!(sent, [expected], "{catalog:?}, {reads} reads");
    }
    assert_eq!(
        reads,
        if matches!(catalog, Catalog::Model | Catalog::Effort) {
            3
        } else if matches!(catalog, Catalog::Picker) {
            2
        } else {
            1
        }
    );
}
#[test]
fn queue_shortcut_submits_a_waiting_prompt() {
    submit(Catalog::Queued, "first parked\x18\n", "first parked");
}
#[test]
fn loaded_folder() {
    submit(Catalog::Loaded, "check\n", "check");
}
#[test]
fn empty() {
    submit(Catalog::Empty, "check\n", "check");
}
#[test]
fn codex() {
    submit(Catalog::Codex, "check\n", "check");
}
#[test]
fn older() {
    submit(Catalog::Older, "check\n", "check");
}
#[test]
fn refused() {
    submit(Catalog::Refused, "check\n", "check");
}
#[test]
fn malformed() {
    submit(Catalog::Malformed, "check\n", "check");
}
#[test]
fn late() {
    submit(Catalog::Late, "check\n", "check");
}
#[test]
fn slash_command() {
    submit(Catalog::Loaded, "/review check\n", "/review check");
}
#[test]
fn skill() {
    submit(Catalog::Loaded, "@audit", "/audit check");
}

fn home_journey(catalog: Catalog) {
    let reason = match catalog {
        Catalog::Refused => "Only the owner",
        Catalog::Older => "is older",
        _ => "The Mac didn't answer",
    };
    use std::{cell::Cell, rc::Rc};
    let app = App::headless(Default::default()).unwrap();
    let (ui, relay) = UnixStream::pair().unwrap();
    let clock = Arc::new(ManualLinkClock::new());
    let mut scene = Scenario {
        catalog,
        reads: 0,
        changed: false,
        created: false,
        sent: Vec::new(),
        proxy: app.proxy(),
        hold_reply: false,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut scene));
        scene.sent
    });
    let observed = Rc::new(Cell::new(false));
    let done = observed.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        clock,
        None,
        |tui| {
            let mut phase = 0;
            let window = tui.weak();
            let no_choices = matches!(
                catalog,
                Catalog::Older | Catalog::Refused | Catalog::Malformed
            );
            tui.app.on_headless_frame(move |cx, frame| {
                let tui=window.upgrade().unwrap();
                let screen=(0..frame.height).map(|y|frame.row(y)).collect::<String>();
                let keys:&[&str]=match phase {
                    0 if screen.contains("Native test") && no_choices => &["escape"],
                    0 if screen.contains("Native test") => &["enter"],
                    1 if no_choices && !screen.contains("Native test")=>{
                        assert!(!screen.contains("Switchboard · Gateway"));
                        phase+=1;
                        cx.app().defer(move |_|{tui.keymap.dispatch("model.list",None);});
                        return;
                    }
                    1 if screen.contains("Native transcript")=> &["ctrl+x","n"],
                    2 if no_choices && screen.contains(reason)=>{
                        tui.toasts.dismiss();
                        &["c","h","e","c","k","enter"]
                    }
                    2 if matches!(&*tui.route(),opencode_tui::Route::Home) && screen.contains("Claude · Auto") && !screen.contains("~/.") && !screen.contains("session folder not reported") && screen.contains("on this Mac")=> &["c","h","e","c","k","enter"],
                    3 if no_choices && screen.contains(reason) && screen.contains("check")=> &[],
                    3 if matches!(catalog,Catalog::Decline) && screen.contains("Not started") && screen.contains("Only an owner") && screen.contains("check")=> {
                        assert!(!screen.contains("Session unavailable"));
                        &[]
                    },
                    3 if matches!(catalog,Catalog::Create)
                        && matches!(&*tui.route(),opencode_tui::Route::Session{id} if id.as_str()=="ses_child")
                        && screen.contains("Native transcript")=> &[],
                    _=>return,
                };
                eprintln!("home phase {phase}");
                phase+=1;
                if keys.is_empty(){done.set(true);cx.quit();return;}
                cx.app().defer(move|cx|{
                    for key in keys{
                        cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                let frame = cx.app().capture().unwrap();
                for row in 0..frame.height {
                    eprintln!("{}", frame.row(row));
                }
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    let sent = server.join().unwrap();
    assert!(observed.get(), "{catalog:?}, sent {sent:?}");
    if matches!(catalog, Catalog::Create) {
        assert_eq!(sent, ["check"]);
    } else {
        assert!(sent.is_empty());
    }
}
#[test]
fn first_prompt_opens_the_created_session() {
    home_journey(Catalog::Create);
}
#[test]
fn a_refused_start_restores_home_over_the_previous_tab() {
    home_journey(Catalog::Decline);
}
#[test]
fn no_home_catalog_explains_picker_and_enter() {
    home_journey(Catalog::Malformed);
}

#[test]
fn opening_the_agent_picker_refreshes_once() {
    submit(Catalog::Picker, "check\n", "check");
}
#[test]
fn old_router_at_home() {
    home_journey(Catalog::Older);
}
#[test]
fn refused_at_home() {
    home_journey(Catalog::Refused);
}

#[test]
fn model_choice_precedes_the_prompt() {
    submit(Catalog::Model, "check\n", "check");
}
#[test]
fn effort_choice_precedes_the_prompt() {
    submit(Catalog::Effort, "check\n", "check");
}

#[test]
fn a_file_mention_sends_only_the_path_in_text() {
    submit(Catalog::FileHit, "@main", "@src/main.rs check");
}
#[test]
fn tab_descends_into_a_remote_folder() {
    submit(Catalog::FolderHit, "@sr", "@src/main.rs check");
}

#[test]
fn a_miss_shows_the_empty_result() {
    submit(Catalog::MissingFile, "@zzzz", "");
}
#[test]
fn a_legacy_file_search_explains_the_missing_tool() {
    submit(Catalog::LegacyFiles, "@zzzz", "");
}

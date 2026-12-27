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
    created: bool,
    sent: Vec<String>,
    proxy: AppProxy,
    clock: Arc<ManualLinkClock>,
}
fn endpoint() -> Value {
    json!({"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"})
}
struct Submitted;
impl Scenario {
    pub fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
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
            "session_capabilities" => {
                self.reads += 1;
                let mut caps = json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/workspace/demo","current":{"model":"sonnet","mode":"code"},"models":[{"id":"sonnet","name":"Sonnet","efforts":["high"]}],"modes":[{"id":"code","name":"code"},{"id":"plan","name":"plan"}],"skills":[{"name":"audit","description":"Audit code"}],"commands":[{"name":"review","description":"Review code"}],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},"can":{"changeSettings":{"yes":true},"attach":{"no":"agentCannot"},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}});
                match self.catalog {
                    Catalog::Loaded
                    | Catalog::Picker
                    | Catalog::Create
                    | Catalog::Decline
                    | Catalog::Queued => {}
                    Catalog::Late => self.clock.advance(Duration::from_secs(90)),
                    Catalog::Malformed => return Some(json!({"bad":true})),
                    Catalog::Refused => return Some(json!({"kind":"refused"})),
                    Catalog::Older => return Some(json!({"kind":"olderRouter"})),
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
                let request = &args["request"];
                assert_eq!(
                    request["action"]["kind"],
                    if matches!(self.catalog, Catalog::Queued) {
                        "queuePrompt"
                    } else {
                        "autoPrompt"
                    }
                );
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
        created: false,
        sent: Vec::new(),
        proxy: app.proxy(),
        clock: clock.clone(),
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut scene));
        (scene.sent, scene.reads)
    });
    app.on_message(|cx, _: &Submitted| cx.quit());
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
                let keys = match phase {
                    0 if screen.contains("Native test") => "\n",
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
                    1 if screen.contains("Native transcript") => input,
                    2 if matches!(catalog, Catalog::Picker) && screen.contains("claude/plan") => {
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
                cx.app().defer(move |cx| {
                    for c in keys.chars() {
                        let key = match c {
                            '\n' => "enter".to_owned(),
                            '\x18' => "ctrl+x".to_owned(),
                            ' ' => "space".to_owned(),
                            ch => ch.to_string(),
                        };
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(&key).unwrap()));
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
    assert_eq!(sent, [expected], "{catalog:?}, {reads} reads");
    assert_eq!(
        reads,
        if matches!(catalog, Catalog::Picker) {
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
        created: false,
        sent: Vec::new(),
        proxy: app.proxy(),
        clock: clock.clone(),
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
                    2 if matches!(&*tui.route(),opencode_tui::Route::Home) && screen.contains("Auto")=> &["c","h","e","c","k","enter"],
                    3 if no_choices && screen.contains(reason) && screen.contains("check")=> &[],
                    3 if matches!(catalog,Catalog::Decline) && screen.contains("Only an owner") && screen.contains("check")=> &[],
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

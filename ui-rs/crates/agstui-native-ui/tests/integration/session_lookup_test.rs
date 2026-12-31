use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{
    cli_arguments::{Invocation, parse},
    run_with_query,
};
use serde_json::{Value, json};
use std::{os::unix::net::UnixStream, sync::Arc};

struct Directory;
impl relay_server::Script for Directory {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, _: &Value) -> Option<Value> {
        if name != "session_list" {
            return None;
        }
        let row = |id: &str, title: &str| {
            json!({"sessionId":id,"machineId":"desktop","title":title,"workspaceId":WORKSPACE,
            "endpoint":{"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"}})
        };
        Some(
            json!({"sessions":[row(SESSION,"Daily Lead"),row("10000000-0000-7000-8000-000000000222","Second Lead"),row("20000000-0000-7000-8000-000000000222","Unrelated")]}),
        )
    }
}

#[test]
fn named_session_launch_uses_the_directory_and_does_not_guess() {
    crate::shell_schedule::one_worker!();
    for query in ["dAiLy", "00000000-", "Lead", "absent"] {
        let Invocation::Lookup(options, query) = parse(
            [
                "--session".into(),
                query.into(),
                "--workspace".into(),
                WORKSPACE.into(),
            ]
            .into_iter(),
        )
        .unwrap() else {
            panic!("expected name lookup")
        };
        let app = crate::shell_schedule::default_app();
        let (ui, relay) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut Directory))
        });
        let observed = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = observed.clone();
        let result = run_with_query(
            app,
            ui,
            options,
            Some(query.clone()),
            Arc::new(ManualLinkClock::new()),
            None,
            |tui| {
                let weak = tui.weak();
                tui.app.on_headless_frame(move |cx,frame|{
                let ui=weak.upgrade().unwrap();
                let text=frame.text();
                match query.as_str(){
                    "Lead" => {
                        if !text.contains("Daily Lead") || !text.contains("Second Lead"){return}
                        assert!(!text.contains("Unrelated"),"{text}");
                        assert!(matches!(&*ui.route(),opencode_tui::Route::Home));
                    }
                    "absent"=>{
                        if !text.contains("No matching session found."){return}
                        assert!(!ui.dialogs.is_open());
                    }
                    _=>assert!(matches!(&*ui.route(),opencode_tui::Route::Session{id} if id.as_str()==SESSION)),
                }
                seen.set(true);
                cx.quit();
            });
            },
        );
        assert_eq!(result, Ok(()));
        server.join().unwrap();
        assert!(observed.get());
    }
}

#[derive(Default)]
struct LoadingDirectory {
    reads: Vec<String>,
    focused: bool,
}

impl relay_server::Script for LoadingDirectory {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "session_list" if !self.focused => {
                self.reads
                    .push(args["directoryRead"].as_str().unwrap().to_owned());
                if self.reads.len() == 1 {
                    return Some(json!({"sessions":[],"partial":true}));
                }
                assert_eq!(self.reads, ["cached", "awaitInitial"]);
                Directory.reply(name, args)
            }
            "session_focus" => {
                assert_eq!(self.reads, ["cached", "awaitInitial"]);
                assert_eq!(args["target"]["sessionId"], SESSION);
                self.focused = true;
                None
            }
            _ => Directory.reply(name, args),
        }
    }
}

#[test]
fn direct_open_awaits_the_initial_directory_before_deciding_an_absent_id() {
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut directory = LoadingDirectory::default();
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut directory));
        directory
    });
    let observed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = observed.clone();
    let result = run_with_query(
        app,
        ui,
        agstui_native_ui::CliOptions {
            session: Some(SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        None,
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let weak = tui.weak();
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                assert!(!frame.text().contains("Session unavailable"));
                assert!(
                    matches!(&*ui.route(),opencode_tui::Route::Session{id} if id.as_str()==SESSION)
                );
                seen.set(true);
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    assert!(server.join().unwrap().focused);
    assert!(observed.get());
}

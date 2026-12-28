//! Drive the actual editor on a Codex session with no Router connection.
use super::*;
use std::{cell::Cell, rc::Rc};

fn exercise(width: u16, height: u16) {
    let app = App::headless(opentui::app::HeadlessOptions {
        width,
        height,
        ..Default::default()
    })
    .unwrap();
    let (ui, relay) = UnixStream::pair().unwrap();
    let mut scene = Scenario {
        catalog: Catalog::Codex,
        reads: 0,
        changed: false,
        created: false,
        sent: Vec::new(),
        proxy: app.proxy(),
        hold_reply: false,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_ordered(relay, Arc::default(), false, None, Some(&mut scene), None);
        scene.sent
    });
    let done = Rc::new(Cell::new(false));
    let observed = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            session: Some(relay_server::SESSION.parse().unwrap()),
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let window = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let screen = frame.text();
                let reason = "The Router isn't connected to Codex yet. Open this chat in Codex.";
                let (state, keys) = match phase {
                    0 if screen.contains("Native transcript")
                        && screen.contains("Codex · Auto")
                        && screen.contains("Open this chat in Codex.") =>
                    {
                        ("open", "/models")
                    }
                    1 if screen.contains("/models") && screen.contains("Switch model") => {
                        ("", "\n")
                    }
                    2 if ui.toasts.current().is_some_and(|n| n.message == reason)
                        && screen.contains("The Router") =>
                    {
                        ("models", "")
                    }
                    3 if ui.toasts.current().is_none() => ("", "keep this draft"),
                    4 if screen.contains("keep this draft") => ("", "\n"),
                    5 if screen.contains("keep this draft") => ("draft", "\x10queue prompt"),
                    6 if ui.dialogs.is_open() && screen.contains("queue prompt") => {
                        assert!(!screen.contains("Queue prompt"), "{screen}");
                        observed.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                if !state.is_empty() {
                    let cells = frame
                        .cells
                        .iter()
                        .enumerate()
                        .filter(|(_, cell)| {
                            !cell.symbol.trim().is_empty() || cell.bg != frame.cells[0].bg
                        })
                        .map(|(i, cell)| {
                            json!([
                                i,
                                cell.symbol,
                                cell.fg.r,
                                cell.fg.g,
                                cell.fg.b,
                                cell.bg.r,
                                cell.bg.g,
                                cell.bg.b
                            ])
                        })
                        .collect::<Vec<_>>();
                    println!(
                        "codex-frame {}",
                        json!([state, frame.width, frame.height, cells])
                    );
                }
                if state == "draft" {
                    assert!(screen.contains("The Router isn't connected to Codex yet."));
                    assert!(screen.contains("Open this chat in Codex."));
                    assert!(!screen.contains("Queue prompt"));
                    ui.keymap.dispatch("prompt.queue", None);
                    assert_eq!(
                        ui.textarea.borrow().as_ref().unwrap().text(),
                        "keep this draft"
                    );
                }
                phase += 1;
                cx.app().defer(move |cx| {
                    if state == "models" {
                        ui.toasts.dismiss();
                    }
                    for c in keys.chars() {
                        let key = match c {
                            '\n' => "enter".to_owned(),
                            ' ' => "space".to_owned(),
                            '\x10' => "ctrl+p".to_owned(),
                            ch => ch.to_string(),
                        };
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(&key).unwrap()));
                    }
                    cx.app().request_redraw();
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                eprintln!("{}", cx.app().capture().unwrap().text());
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    assert!(server.join().unwrap().is_empty());
    assert!(done.get(), "Codex composer at {width}x{height}");
}

#[test]
fn narrow_codex() {
    exercise(48, 24);
}
#[test]
fn standard_codex() {
    exercise(80, 24);
}
#[test]
fn wide_codex() {
    exercise(120, 36);
}

use super::*;
pub(super) fn home_journey(catalog: Catalog, order: Order) {
    exercise(catalog, order, None)
}

fn exercise(catalog: Catalog, order: Order, opening: Option<&'static [&'static str]>) {
    exercise_prompt(catalog, order, opening, false);
}

pub(super) fn home_skill(catalog: Catalog, order: Order) {
    exercise_prompt(catalog, order, None, true)
}

fn exercise_prompt(
    catalog: Catalog,
    order: Order,
    opening: Option<&'static [&'static str]>,
    skill: bool,
) {
    let reason = match catalog {
        Catalog::Refused => "Only the owner",
        Catalog::Older => "is older",
        _ => "The Mac didn't answer",
    };
    use std::{cell::Cell, rc::Rc};
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let clock = Arc::new(ManualLinkClock::new());
    let gate = ListGate::new(&app, order, true, None);
    let peer_gate = gate.clone();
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
        relay_server::serve_ordered(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut scene),
            Some(peer_gate),
        );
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
                let tui = window.upgrade().unwrap();
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let home = matches!(&*tui.route(), opencode_tui::Route::Home);
                if opening.is_some() && phase == 2 && home {
                    assert!(
                        tui.toasts.current().is_none(),
                        "opening Home displayed {:?}",
                        tui.toasts.current().map(|toast| toast.message)
                    );
                }
                let send: &[&str] = if skill {
                    &[
                        "/", "m", "y", "-", "s", "k", "i", "l", "l", "space", "g", "o", "enter",
                    ]
                } else {
                    &["c", "h", "e", "c", "k", "enter"]
                };
                let keys: &[&str] = match phase {
                    0 if screen.contains("Native test") && no_choices => &["escape"],
                    0 if screen.contains("Native test") => &["enter"],
                    1 if no_choices
                        && order == Order::KeysFirst
                        && gate.arrived()
                        && !tui.dialogs.is_open() =>
                    {
                        phase += 1;
                        send
                    }
                    1 if no_choices
                        && order == Order::ListsFirst
                        && !screen.contains("Native test") =>
                    {
                        assert!(!screen.contains("Switchboard · Gateway"));
                        phase += 1;
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("model.list", None);
                        });
                        return;
                    }
                    1 if screen.contains("Native transcript")
                        && (opening.is_none() || screen.contains("Claude · Code")) =>
                    {
                        opening.unwrap_or(&["ctrl+x", "n"])
                    }
                    2 if no_choices && screen.contains(reason) => {
                        tui.toasts.dismiss();
                        send
                    }
                    2 if home && order == Order::KeysFirst && gate.arrived() => send,
                    2 if home
                        && order == Order::ListsFirst
                        && !screen.contains("Models and modes appear after the first chat.")
                        && !screen.contains("Until then the agent uses its own.")
                        && screen.contains("Claude · Auto")
                        && !screen.contains("~/.")
                        && !screen.contains("session folder not reported")
                        && !screen.contains("on another Mac") =>
                    {
                        send
                    }
                    3 if no_choices && screen.contains(reason) && screen.contains("check") => &[],
                    3 if matches!(catalog, Catalog::Decline)
                        && screen.contains("Not started")
                        && screen.contains("Only an owner")
                        && screen.contains("check") =>
                    {
                        assert!(!screen.contains("Session unavailable"));
                        &[]
                    }
                    3 if matches!(catalog, Catalog::Create)
                        && matches!(&*tui.route(), opencode_tui::Route::Session { id }
                            if id.as_str() == "ses_child")
                        && screen.contains("Native transcript") =>
                    {
                        &[]
                    }
                    _ => return,
                };
                eprintln!("home phase {phase} order={order:?} catalog ready={} gate arrived={} agent={:?}",tui.local.catalog_ready(),gate.arrived(),tui.local.agent().map(|a|a.id.to_string()));
                phase += 1;
                if keys.is_empty() {
                    done.set(true);
                    cx.quit();
                    return;
                }
                let release = gate.clone();
                let submit = phase == 3;
                cx.app().defer(move |cx| {
                    for key in keys {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                    if submit {
                        release.release();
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
    assert!(observed.get(), "{catalog:?} {order:?}, sent {sent:?}");
    if matches!(catalog, Catalog::Create) {
        assert_eq!(sent, [if skill { "/my-skill go" } else { "check" }]);
    } else {
        assert!(sent.is_empty());
    }
}

#[test]
fn slash_new_has_no_agent_notice() {
    exercise(
        Catalog::Create,
        Order::KeysFirst,
        Some(&["/", "n", "e", "w", "enter"]),
    );
}
#[test]
fn slash_clear_has_no_agent_notice() {
    exercise(
        Catalog::Create,
        Order::KeysFirst,
        Some(&["/", "c", "l", "e", "a", "r", "enter"]),
    );
}
#[test]
fn shortcut_has_no_agent_notice() {
    exercise(Catalog::Create, Order::KeysFirst, Some(&["ctrl+x", "n"]));
}

#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! V6 for the live follow: across cuts and reconnects it continues where
//! certified or rebases on a witnessed baseline, hands each event on once in
//! the source's order, and drops what an old connection still sends.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_core::{
    Coverage, FollowEffect, FollowTerminal, WitnessAnswer, WitnessVerdict,
};
use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs, NegativeControls,
    SourceEvent, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS,
};
use agentstudio_link_wire::{EventNumber, FollowEnd};

use crate::turmoil_harness::{
    ScriptedRouter, collect_live, dial, follow_effect, frame, hello, next, screen, session,
    simulation, start_daemon, wait_for_follow_after, write_events,
};

/// The follow resumes only under certified continuation, and after a
/// reconnect only from a new witnessed baseline; events handed on before a
/// cut that were never confirmed are covered by that baseline, each once.
#[test]
fn turmoil_link_follow_continues_certified_then_rebases_after_a_reconnect_each_event_once() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router);
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        let mut handed: Vec<u64> = Vec::new();
        let live = |range: std::ops::RangeInclusive<u64>| {
            for event in range {
                daemon.send(DaemonCommand::Live {
                    session: session("a"),
                    event: SourceEvent {
                        event: EventNumber(event),
                        frame: frame(event),
                    },
                });
            }
        };
        async fn collect(outputs: &mut GatewayOutputs, handed: &mut Vec<u64>, through: u64) {
            while handed.last().copied().unwrap_or(0) < through {
                let event = next(outputs, Duration::from_secs(5), |output| match output {
                    GatewayOutput::LiveEvent { event, .. } => Some(event.0),
                    _ => None,
                })
                .await
                .expect("live event arrives");
                handed.push(event);
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        live(1..=10);
        collect(&mut outputs, &mut handed, 10).await;
        // The scripted plugin witnesses everything handed on.
        gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(10),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
        // The Router cuts the follow off for falling behind: certified.
        daemon.send(DaemonCommand::EndFollow {
            session: session("a"),
            end: FollowEnd::Continue,
        });
        let resumed = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::Follow(FollowEffect::OpenAttempt(start)) => Some(*start),
                _ => None,
            },
        )
        .await;
        assert_eq!(
            resumed,
            Some(agentstudio_link_wire::FollowStart::After {
                position: EventNumber(10)
            }),
            "certified continuation resumes after the witnessed position"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        live(11..=15);
        collect(&mut outputs, &mut handed, 15).await;
        // Events 13..=15 are handed on but never witnessed; then a cut.
        gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(12),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::AbandonConnection);
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        dial(&gateway).await;
        let rebase = next(&mut outputs, Duration::from_secs(5), |output| {
            matches!(output, GatewayOutput::Follow(FollowEffect::NeedBaseline)).then_some(())
        })
        .await;
        assert!(
            rebase.is_some(),
            "a reconnect takes a new witnessed baseline"
        );
        // The session moved on while the link was down: the newest cut is
        // 20, and 13..=20 are inside the baseline page, never replayed.
        gateway.send(GatewayCommand::BaselineWitnessed {
            history: 1,
            cut: EventNumber(20),
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        live(21..=25);
        collect(&mut outputs, &mut handed, 25).await;
        let expected: Vec<u64> = (1..=15).chain(21..=25).collect();
        assert_eq!(handed, expected, "each event once, in the source's order");
        Ok(())
    });
    sim.run().unwrap();
}

/// One follow across a cut, with a scripted screen: it applied events 1..=10
/// of the 12 handed on, and was witnessed through 8. Returns what the screen
/// ends up holding.
fn follow_across_a_cut(controls: NegativeControls) -> Vec<u64> {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router.clone());
    let screen_record = Arc::new(Mutex::new(Vec::new()));
    let result = screen_record.clone();
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            controls,
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let write = |events: std::ops::RangeInclusive<u64>, live: bool| {
            for event in events {
                router.lock().unwrap().log.push(event);
                if live {
                    daemon.send(DaemonCommand::Live {
                        session: session("a"),
                        event: SourceEvent {
                            event: EventNumber(event),
                            frame: frame(event),
                        },
                    });
                }
            }
        };
        let mut handed = 0;
        write(1..=12, true);
        while handed < 12 {
            let event = next(
                &mut outputs,
                Duration::from_secs(5),
                |output| match output {
                    GatewayOutput::LiveEvent { event, .. } => Some(event.0),
                    _ => None,
                },
            )
            .await
            .expect("live event");
            handed = event;
            // The screen applied 1..=10; 11 and 12 were still queued at the cut.
            if event <= 10 {
                screen_record.lock().unwrap().push(event);
            }
        }
        gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(8),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
        tokio::time::sleep(Duration::from_millis(50)).await;
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::AbandonConnection);
        // The session moves on while the link is down.
        write(13..=14, false);
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        dial(&gateway).await;
        // Until the screen knows whether a rebase is asked, every live event
        // that arrives is applied as it comes (a wrong build sends some).
        let mut rebase = false;
        while let Some(output) =
            next(
                &mut outputs,
                Duration::from_millis(300),
                |output| match output {
                    GatewayOutput::Follow(FollowEffect::NeedBaseline) => Some(None),
                    GatewayOutput::LiveEvent { event, .. } => Some(Some(event.0)),
                    _ => None,
                },
            )
            .await
        {
            match output {
                None => {
                    rebase = true;
                    break;
                }
                Some(event) => screen_record.lock().unwrap().push(event),
            }
        }
        if rebase {
            // The new witnessed baseline replaces the screen at the newest cut.
            *screen_record.lock().unwrap() = (1..=14).collect();
            gateway.send(GatewayCommand::BaselineWitnessed {
                history: 1,
                cut: EventNumber(14),
            });
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        write(15..=17, true);
        loop {
            let event = next(
                &mut outputs,
                Duration::from_secs(2),
                |output| match output {
                    GatewayOutput::LiveEvent { event, .. } => Some(event.0),
                    _ => None,
                },
            )
            .await;
            let Some(event) = event else {
                break;
            };
            screen_record.lock().unwrap().push(event);
            if event == 17 {
                break;
            }
        }
        Ok(())
    });
    sim.run().unwrap();
    result.lock().unwrap().clone()
}

#[test]
fn turmoil_link_both_wrong_resumes_fail_and_the_witnessed_baseline_holds() {
    let expected: Vec<u64> = (1..=17).collect();
    assert_eq!(
        follow_across_a_cut(NegativeControls::none()),
        expected,
        "the new witnessed baseline: each event once, in order"
    );
    if !cfg!(feature = "test-support") {
        println!("the forced wrong resumes need --features test-support; product arm only");
        return;
    }
    let from_daemon = follow_across_a_cut(NegativeControls {
        resume_from_daemon_position: true,
        ..NegativeControls::none()
    });
    assert_ne!(from_daemon, expected, "resume from the daemon's position");
    assert!(
        !from_daemon.contains(&11) && !from_daemon.contains(&12),
        "it misses what was handed on but never applied: {from_daemon:?}"
    );
    let from_old_witness = follow_across_a_cut(NegativeControls {
        resume_from_pre_loss_witness: true,
        ..NegativeControls::none()
    });
    assert_ne!(
        from_old_witness, expected,
        "resume from the pre-loss witness"
    );
    let repeats = from_old_witness
        .iter()
        .filter(|event| **event == 9 || **event == 10)
        .count();
    assert_eq!(
        repeats, 4,
        "it repeats what was applied but not yet witnessed: {from_old_witness:?}"
    );
}

/// The Router cuts the follow off with every report witnessed: certified
/// continuation reads again from the witnessed position. It then finds that
/// position can no longer be read and ends the follow as start again: the
/// follow ends, nothing more is handed on, and it is not opened again.
#[test]
fn turmoil_link_a_position_that_can_no_longer_be_read_ends_the_follow_as_start_again() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        write_events(&router, &daemon, 1..=5, true);
        let mut handed = Vec::new();
        collect_live(&mut outputs, &mut handed, 5).await;
        gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(5),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
        daemon.send(DaemonCommand::EndFollow {
            session: session("a"),
            end: FollowEnd::Continue,
        });
        let ending = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::FollowEnded(end) => Some(*end),
                _ => None,
            },
        )
        .await;
        assert_eq!(ending, Some(FollowEnd::Continue));
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::OpenAttempt(
                agentstudio_link_wire::FollowStart::After {
                    position: EventNumber(5)
                }
            )),
            "certified continuation reads again from the witnessed position"
        );
        wait_for_follow_after(&router, 5, 1).await;
        // The Router can no longer read from 5: it ends the follow.
        daemon.send(DaemonCommand::EndFollow {
            session: session("a"),
            end: FollowEnd::StartAgain,
        });
        let ending = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::FollowEnded(end) => Some(*end),
                _ => None,
            },
        )
        .await;
        assert_eq!(ending, Some(FollowEnd::StartAgain));
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::Ended(FollowTerminal::Ended(
                FollowEnd::StartAgain
            ))),
            "the follow ends as start again"
        );
        write_events(&router, &daemon, 6..=8, true);
        let more = next(
            &mut outputs,
            Duration::from_secs(2),
            |output| match output {
                GatewayOutput::LiveEvent { event, .. } => Some(format!("live {}", event.0)),
                GatewayOutput::Follow(effect) => Some(format!("{effect:?}")),
                _ => None,
            },
        )
        .await;
        assert_eq!(more, None, "nothing more is handed on or opened");
        assert_eq!(handed, vec![1, 2, 3, 4, 5]);
        assert_eq!(
            router.lock().unwrap().follows_after,
            vec![0, 5],
            "no attempt after the follow ended"
        );
        Ok(())
    });
    sim.run().unwrap();
}

/// A live piece that does not continue from the text held: the stretch
/// after the last event handed on is asked for again. The connection is
/// lost while that stretch is being read again; after the reconnect a new
/// witnessed baseline is taken and the follow resumes after its cut, with
/// nothing repeated and nothing from inside the baseline handed on.
#[test]
fn turmoil_link_a_live_piece_out_of_step_rereads_and_a_loss_during_the_reread_rebases() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter {
        silent_follow_after: Some(5),
        ..ScriptedRouter::default()
    }));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        write_events(&router, &daemon, 1..=5, true);
        let mut handed = Vec::new();
        collect_live(&mut outputs, &mut handed, 5).await;
        // Piece 6 is lost before the link; 7 does not continue from 5.
        write_events(&router, &daemon, 6..=6, false);
        daemon.send(DaemonCommand::SkipLiveFrame {
            session: session("a"),
        });
        write_events(&router, &daemon, 7..=7, true);
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::RereadStretch {
                after: EventNumber(5)
            }),
            "the text after the last event handed on is asked for again"
        );
        // The Router has taken the re-read and not answered it: the stretch
        // is being read again when the connection is lost.
        wait_for_follow_after(&router, 5, 1).await;
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::AbandonConnection);
        assert!(
            next(&mut outputs, Duration::from_secs(5), |output| {
                matches!(output, GatewayOutput::ConnectionLost { .. }).then_some(())
            })
            .await
            .is_some()
        );
        write_events(&router, &daemon, 8..=9, false);
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        dial(&gateway).await;
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::NeedBaseline),
            "after the loss, a new witnessed baseline"
        );
        gateway.send(GatewayCommand::BaselineWitnessed {
            history: 1,
            cut: EventNumber(9),
        });
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::OpenAttempt(
                agentstudio_link_wire::FollowStart::After {
                    position: EventNumber(9)
                }
            )),
            "the follow resumes after the baseline's cut"
        );
        wait_for_follow_after(&router, 9, 1).await;
        write_events(&router, &daemon, 10..=12, true);
        collect_live(&mut outputs, &mut handed, 12).await;
        assert_eq!(
            handed,
            vec![1, 2, 3, 4, 5, 10, 11, 12],
            "6 to 9 are inside the baseline; nothing repeats"
        );
        Ok(())
    });
    sim.run().unwrap();
}

/// After a reconnect, the old connection's last live events arrive late on
/// the new one: each is dropped and counted, and what is handed on is
/// exactly the source's events, each once and in order.
#[test]
fn turmoil_link_old_connection_live_data_on_the_new_connection_is_dropped_and_counted() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        let first = dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        write_events(&router, &daemon, 1..=5, true);
        let mut handed = Vec::new();
        collect_live(&mut outputs, &mut handed, 5).await;
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::AbandonConnection);
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        let second = dial(&gateway).await;
        assert_ne!(first, second);
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::NeedBaseline)
        );
        gateway.send(GatewayCommand::BaselineWitnessed {
            history: 1,
            cut: EventNumber(5),
        });
        wait_for_follow_after(&router, 5, 1).await;
        let stale_before = gateway.stats().stale_frames_dropped;
        // The old connection's last three events, delivered late on the new
        // connection's follow stream, still naming the old connection.
        for event in 3..=5 {
            daemon.send(DaemonCommand::LateLiveFromConnection {
                session: session("a"),
                connection: first,
                event: SourceEvent {
                    event: EventNumber(event),
                    frame: frame(event),
                },
            });
        }
        write_events(&router, &daemon, 6..=8, true);
        collect_live(&mut outputs, &mut handed, 8).await;
        assert_eq!(
            handed,
            (1..=8).collect::<Vec<u64>>(),
            "exactly the source's events, each once, in order"
        );
        let dropped = gateway.stats().stale_frames_dropped - stale_before;
        assert_eq!(
            dropped, 3,
            "each late old-connection event is dropped and counted"
        );
        Ok(())
    });
    sim.run().unwrap();
}

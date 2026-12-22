use super::{CHECK, LATEST, RECONNECT, RESTORE, STOP, label, recoverable};
use crate::{
    PluginAction, ScreenSnapshot,
    fixture::{Fixture, active},
};
use agentstudio_gateway_contract::session_command_wire::{
    CommandNotTakenReason, CommandRefusalCause, SessionCommandOutcome as Outcome,
    UnknownCommandCause,
};
use agstui_driving_core::{CommandKind, CommandLifecycle as Life, TrackedCommand};
use opencode_plugin_abi::{Registered, interact::Handled, types::V2Event};
use serde_json::json;

fn command(lifecycle: Life) -> TrackedCommand {
    TrackedCommand {
        target: active().target,
        kind: CommandKind::Prompt,
        command_id: "cmd".into(),
        turn_id: None,
        lifecycle,
        returned_text: Some(" exact\ntext ".into()),
        router_reply: None,
        detached_reconciling: false,
    }
}

#[test]
fn every_lifecycle_has_a_label_and_only_unknown_results_can_poll() {
    for (life, wide, narrow, poll) in [
        (Life::Submitting, "Submitting", "Submit", false),
        (
            Life::UncertainTransport {
                cause: "lost".into(),
            },
            "Uncertain transport",
            "Uncertain",
            true,
        ),
        (Life::Wire(Outcome::Waiting), "Waiting", "Wait", false),
        (Life::Wire(Outcome::InFlight), "In flight", "Sent", false),
        (Life::Wire(Outcome::Staging), "Staging", "Stage", false),
        (
            Life::Wire(Outcome::CheckingStatus),
            "Checking status",
            "Checking",
            false,
        ),
        (
            Life::Wire(Outcome::Unknown {
                cause: UnknownCommandCause::LinkDropped,
            }),
            "Unknown",
            "Unknown",
            true,
        ),
        (
            Life::Wire(Outcome::CannotTellYet),
            "Cannot tell yet",
            "Not yet",
            true,
        ),
        (
            Life::Wire(Outcome::Unreachable),
            "Unreachable",
            "Offline",
            true,
        ),
        (
            Life::Wire(Outcome::UnknownCommand),
            "Unknown command",
            "Unknown ID",
            false,
        ),
        (
            Life::Wire(Outcome::NotTaken {
                reason: CommandNotTakenReason::BadRequest,
            }),
            "Not taken",
            "Not taken",
            false,
        ),
        (
            Life::Wire(Outcome::OnRecord { receipt: 9 }),
            "On record",
            "Recorded",
            false,
        ),
        (
            Life::Wire(Outcome::NotAdmitted),
            "Not admitted",
            "Not admitted",
            false,
        ),
        (
            Life::Wire(Outcome::Refused {
                reason: CommandRefusalCause::BadRequest,
            }),
            "Refused",
            "Refused",
            false,
        ),
        (
            Life::Wire(Outcome::Cancelled),
            "Cancelled",
            "Cancelled",
            false,
        ),
        (Life::Wire(Outcome::Read), "Read", "Read", false),
    ] {
        assert_eq!(label(&life, false), wide);
        assert_eq!(label(&life, true), narrow);
        let mut session = active();
        session.commands.push(command(life));
        let fixture = Fixture::new(ScreenSnapshot {
            active: Some(session),
            ..Default::default()
        });
        for grid in crate::fixture::GRIDS {
            let view = fixture.view("switchboard.status", grid);
            assert_eq!(
                crate::fixture::text(&view),
                if grid.0 <= 48 { narrow } else { wide }
            );
        }
        fixture.command(CHECK);
        assert_eq!(
            matches!(fixture.actions.try_recv(),Ok(PluginAction::CheckCommandStatus(args)) if args.command_id=="cmd"),
            poll
        );
    }
}

#[test]
fn restored_draft_and_interrupt_are_bound_to_the_actual_outcome_and_turn() {
    let mut session = active();
    let mut prompt = command(Life::Wire(Outcome::OnRecord { receipt: 4 }));
    let claimed = Default::default();
    assert!(recoverable(&prompt, &claimed).is_none());
    prompt.router_reply = Some(json!({"ending":{"kind":"refused"}}));
    assert_eq!(recoverable(&prompt, &claimed), Some(" exact\ntext "));
    session.commands.push(prompt);
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    assert_eq!(fixture.command(RESTORE), Handled::Consume);
    assert_eq!(fixture.command(STOP), Handled::Pass);
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .running_turn_id = Some("turn-A".into());
    assert_eq!(fixture.command(STOP), Handled::Consume);
    assert_eq!(fixture.command(STOP), Handled::Pass);
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Interrupt{turn_id,..}) if turn_id=="turn-A")
    );
    assert!(fixture.actions.try_recv().is_err());
    assert_eq!(fixture.command(LATEST), Handled::Pass);
}

#[test]
fn lag_and_ended_require_explicit_refresh() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    for kind in ["switchboard.events.lagged", "switchboard.observation.ended"] {
        assert_eq!(fixture.command(RECONNECT), Handled::Pass);
        let event = V2Event::Unknown(json!({"type":kind,"data":{}}));
        let (_, handler) = fixture
            .registry
            .events()
            .find(|(types, _)| types.iter().any(|s| s == kind))
            .unwrap();
        handler(Registered::new("host", None).setup().host(), &event);
        assert_eq!(fixture.command(RECONNECT), Handled::Consume);
        assert!(
            matches!(fixture.actions.try_recv(),Ok(PluginAction::Reconnect(t)) if t==active().target)
        );
        fixture.handle.state().finish_reconnect(&active().target);
    }
}

#[test]
fn trimmed_window_offers_live_tail_reload() {
    use opencode_plugin_abi::{Node, Render};
    let mut session = active();
    session.newer_trimmed = true;
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    let (_, _, render) = fixture.registry.renders().next().unwrap();
    let mut host = Registered::new("host", None);
    let Render::Show(Node::Box { children, .. }) = render(
        host.setup().host(),
        &Default::default(),
        &Default::default(),
    ) else {
        panic!("missing reload action")
    };
    assert!(children.iter().any(|node| matches!(node, Node::Text {spans, ..} if spans.iter().any(|span| span.text == "Reload live tail"))));
    assert_eq!(fixture.command(LATEST), Handled::Consume);
    assert!(
        matches!(fixture.actions.try_recv(), Ok(PluginAction::JumpLatest(target)) if target == active().target)
    );
}

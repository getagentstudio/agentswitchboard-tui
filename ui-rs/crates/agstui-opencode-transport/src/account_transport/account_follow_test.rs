use super::*;
use agentstudio_gateway_contract::{
    observation_records::OrderedRecord,
    session_commands_ext_wire::{
        AccountStateChangedPayload, AccountSwitchRefusalCode as Code,
        SessionAccountSwitchOutcome as Outcome, SessionAccountSwitchState as View,
    },
};
#[tokio::test]
async fn account_repair_badge_tracks_profile_without_dialog() {
    let (t, backend) = setup();
    open(&t).await;
    let (generation, target) = t.account_context("ses_demo").unwrap();
    let caps = |label: &str| {
        serde_json::from_value::<agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities>(json!({"currentAccountLabel":label,"accountSwitchSupported":true,"agentProgram":"codex","state":"loaded","current":{},"models":[],"modes":[],"skills":[],"commands":[],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},"can":{"changeSettings":{"no":"noCatalogue"},"fork":{"yes":true},"findFiles":{"yes":true},"attach":{"no":"agentCannot"},"compact":{"yes":true}}})).unwrap()
    };
    t.lock().selection.current = Some((target, caps("A")));
    t.apply_event(
        generation,
        Event::SnapshotEnd(Cursor {
            epoch: 9,
            sequence: 0,
        }),
    )
    .unwrap();
    let emit = |sequence, profile: &str, label: Option<&str>| {
        let payload = AccountStateChangedPayload {
            current_profile_id: Some(profile.into()),
            current_label: label.map(String::from),
            switch_state: View::Idle,
            terminal_outcome: Some(match label {
                Some(name) => Outcome::Switched {
                    switch_id: "switch".into(),
                    from_profile_id: Some("a".into()),
                    to_profile_id: profile.into(),
                    to_label: name.into(),
                    warnings: vec![],
                },
                None => Outcome::Refused {
                    code: Code::TargetCollision,
                },
            }),
        };
        t.apply_event(
            generation,
            Event::Live {
                cursor: Cursor { epoch: 9, sequence },
                record: OrderedRecord {
                    sequence,
                    event: TranscriptEvent::AccountStateChanged {
                        payload: Box::new(payload),
                    },
                },
            },
        )
        .unwrap();
    };
    assert_eq!(t.current_account_label("ses_demo").as_deref(), Some("A"));
    emit(1, "b", Some("B"));
    assert_eq!(t.current_account_label("ses_demo").as_deref(), Some("B"));
    emit(2, "b", None);
    assert_eq!(t.current_account_label("ses_demo").as_deref(), Some("B"));
    *backend.catalog_override.lock().unwrap() = Some(caps("C"));
    emit(3, "c", None);
    assert_eq!(t.current_account_label("ses_demo"), None);
    let reads = backend
        .catalog_reads
        .load(std::sync::atomic::Ordering::SeqCst);
    tokio::task::yield_now().await;
    assert_eq!(
        backend
            .catalog_reads
            .load(std::sync::atomic::Ordering::SeqCst),
        reads + 1
    );
    assert_eq!(t.current_account_label("ses_demo").as_deref(), Some("C"));
}

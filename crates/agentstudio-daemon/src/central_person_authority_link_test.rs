use super::*;
use crate::person_authority_settings::UpgradeAttemptOutcome as Outcome;
use agentstudio_link_quiche::ManualLinkClock;
use std::task::Poll;

#[test]
fn central_reconnect_close_has_a_distinct_planner_event() {
    let code = central_link_protocol::PersonLinkCloseCode::Reconnect.code();
    assert_eq!(
        session_event(&LinkLoss::CloseCode(code)),
        Event::Close4104PersonReconnect
    );
}

fn acquire(previous_outcome: Outcome) -> Action {
    Action::AcquireCredential { previous_outcome }
}

async fn advance_backoff(
    plan: &mut PersonAuthorityReconnectPlan,
    clock: &ManualLinkClock,
    event: Event,
    protected: bool,
) -> u64 {
    let actions = plan.step(event);
    let [Action::ScheduleBackoff { delay_ms }] = actions.as_slice() else {
        panic!("expected backoff")
    };
    let (tx, mut rx) = watch::channel(());
    let mut wait = Box::pin(wait_backoff(clock, &mut rx, *delay_ms, protected));
    assert!(futures_util::poll!(&mut wait).is_pending());
    if protected {
        tx.send(()).unwrap();
        assert!(futures_util::poll!(&mut wait).is_pending());
    }
    clock.advance(Duration::from_millis(*delay_ms - 1));
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.advance(Duration::from_millis(1));
    assert_eq!(
        futures_util::poll!(&mut wait),
        Poll::Ready(Event::BackoffElapsed)
    );
    *delay_ms
}

#[tokio::test]
async fn unavailable_provider_after_503_consumes_previous_outcome_once() {
    let clock = ManualLinkClock::at_unix_ms(0);
    let mut plan = PersonAuthorityReconnectPlan::new(42);
    assert_eq!(plan.step(Event::Start), [acquire(Outcome::Initial)]);
    assert_eq!(plan.step(Event::CredentialIssued), [Action::Dial]);
    advance_backoff(&mut plan, &clock, Event::UpgradeRefused503, false).await;
    assert_eq!(
        plan.step(Event::BackoffElapsed),
        [acquire(Outcome::CentralUnavailable503)]
    );
    advance_backoff(
        &mut plan,
        &clock,
        credential_event(Acquisition::ProviderUnavailable),
        false,
    )
    .await;
    assert_eq!(
        plan.step(Event::BackoffElapsed),
        [acquire(Outcome::Initial)]
    );
}

#[tokio::test]
async fn server_cooldown_is_not_cut_short_by_an_update() {
    let clock = ManualLinkClock::at_unix_ms(0);
    let mut plan = PersonAuthorityReconnectPlan::new(42);
    let _ = plan.step(Event::Start);
    let _ = plan.step(Event::CredentialIssued);
    let retry_after_ms = retry_after_ms(&hyper::header::HeaderValue::from_static("60"));
    assert_eq!(
        advance_backoff(
            &mut plan,
            &clock,
            Event::UpgradeRefused429 { retry_after_ms },
            true
        )
        .await,
        60000
    );
    assert_eq!(
        plan.step(Event::BackoffElapsed),
        [acquire(Outcome::UpgradeRefused { status: 429 })]
    );
}

#[tokio::test]
async fn closing_an_unconfigured_provider_ends_the_task_without_dialling() {
    let clock = ManualLinkClock::at_unix_ms(0);
    let authority = DaemonAuthority::new(
        std::sync::Arc::new(clock),
        crate::central_authority_feed::tests::v7_text(0x41, 0)
            .parse()
            .unwrap(),
        crate::central_authority_feed::tests::v7_text(0x31, 0)
            .parse()
            .unwrap(),
        workspace_capability_ticket::ValidatedTicketKeySet::try_new(0, []).unwrap(),
        Default::default(),
    );
    let (tx, rx) = watch::channel(());
    let mut driver = Box::pin(run_person_authority_link(
        crate::person_authority_settings::tests::settings(),
        authority.clone(),
        rx,
        crate::person_authority_settings::UnconfiguredProvider,
    ));
    assert!(futures_util::poll!(&mut driver).is_pending());
    assert!(authority.fence().feed_epoch.is_none());
    drop(tx);
    assert!(futures_util::poll!(&mut driver).is_ready());
}

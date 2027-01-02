use super::*;
use agentstudio_link_wire::{FollowEnd, TicketRefusalReason};

#[test]
fn failures_wake_only_the_admitted_link_and_bursts_are_bounded() {
    let clock = Arc::new(agentstudio_link_quiche::ManualLinkClock::at_unix_ms(1000));
    let (sender, mut rx) = mpsc::channel(1);
    let mut wake = RefreshWake {
        sender,
        clock: clock.clone(),
        next: None,
    };
    let id = ConnectionNumber(2);
    let refusal = |connection| GatewayOutput::WorkspaceTicketRefused {
        connection,
        reason: TicketRefusalReason::AuthorityUnavailable,
    };
    wake.observe(id, &refusal(ConnectionNumber(1)));
    wake.observe(id, &GatewayOutput::FollowEnded(FollowEnd::Continue));
    assert!(rx.try_recv().is_err());
    for signal in [
        GatewayOutput::FollowEnded(FollowEnd::Stop),
        GatewayOutput::FollowEnded(FollowEnd::NotAdmitted),
        GatewayOutput::PageEnded {
            request: agentstudio_link_wire::RequestId(7),
            end: agentstudio_link_wire::PageEnd::Refused {
                reason: agentstudio_link_wire::PageRefusalReason::NotAdmitted,
            },
        },
    ] {
        wake.observe(id, &signal);
        assert!(rx.try_recv().is_err());
    }
    for _ in 0..2 {
        wake.observe(id, &refusal(id));
        rx.try_recv().unwrap();
        wake.observe(id, &refusal(id));
        assert!(rx.try_recv().is_err());
        clock.advance(super::super::person_link_ticket_refresh::RETRY_AFTER);
    }
}

#[tokio::test]
async fn account_link_steps_down_only_for_an_unsupported_version() {
    use agentstudio_link_wire::{ControlRefusal, WireVersion};
    for supported in 1..=3 {
        let mut offers = Vec::new();
        let result = negotiate_machine_link(|version| {
            offers.push(version.0);
            let result = if version.0 == supported {
                Ok(version)
            } else {
                let refusal = ControlRefusal::UnsupportedVersion {
                    offered: version.0,
                    served: supported,
                };
                assert!(matches!(
                    first_ticket_answer(&GatewayOutput::ControlRefused(refusal)),
                    Some(TicketAnswer::Legacy)
                ));
                Err(MachineLinkRefusal::Legacy)
            };
            std::future::ready(result)
        })
        .await
        .unwrap();
        assert_eq!(result, WireVersion(supported));
        assert_eq!(offers, (supported..=3).rev().collect::<Vec<_>>());
    }
    for legacy in [true, false] {
        let mut offers = Vec::new();
        let result = negotiate_machine_link(|version| {
            offers.push(version.0);
            std::future::ready(Err::<(), _>(if legacy {
                MachineLinkRefusal::Legacy
            } else {
                MachineLinkRefusal::TicketRefused
            }))
        })
        .await;
        if legacy {
            assert!(matches!(result, Err(MachineLinkRefusal::Legacy)));
            assert_eq!(offers, [3, 2, 1]);
        } else {
            assert!(matches!(result, Err(MachineLinkRefusal::TicketRefused)));
            assert_eq!(offers, [3]);
        }
    }
}

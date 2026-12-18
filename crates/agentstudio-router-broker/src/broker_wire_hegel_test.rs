use super::*;
use crate::cdhash_manifest::{
    CdhashManifest, MIN_TUI_RELEASE_VERSION, ReleaseVersion, tests::signed_fixture,
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;

#[test]
fn frame_lengths_obey_their_class() {
    let mut reach = ReachTracker::new(&[
        "control accepted",
        "control refused",
        "feed accepted",
        "feed refused",
    ]);
    hegel::Hegel::new(|tc| {
        let feed = tc.draw(gs::integers::<u8>().max_value(1)) == 1;
        let cap = if feed { 262144 } else { 65536 };
        let size = match tc.draw(gs::integers::<u8>().max_value(4)) {
            0 => cap,
            1 => cap + 1,
            2 => cap - 1,
            _ => tc.draw(gs::integers::<usize>()).min(cap + 2).max(2),
        };
        let payload = "x".repeat(size - 2);
        let mut bytes = Vec::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let result = runtime.block_on(write_frame(&mut bytes, &payload, cap));
        if size <= cap {
            result.unwrap();
            assert_eq!(bytes.len(), size + 4);
            let got: String = runtime
                .block_on(async {
                    if feed {
                        read_feed(&mut bytes.as_slice()).await
                    } else {
                        read_control(&mut bytes.as_slice()).await
                    }
                })
                .unwrap();
            assert_eq!(got, payload);
            reach.mark(if feed {
                "feed accepted"
            } else {
                "control accepted"
            });
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert!(bytes.is_empty());
            reach.mark(if feed {
                "feed refused"
            } else {
                "control refused"
            });
        }
    })
    .settings(campaign_settings("broker lengths", 1000))
    .run();
    reach.assert_all_reached();
}
fn roundtrip<T: Serialize + DeserializeOwned + Eq + std::fmt::Debug>(item: T) {
    let bytes = serde_json::to_vec(&item).unwrap();
    assert_eq!(serde_json::from_slice::<T>(&bytes).unwrap(), item);
}
#[test]
fn typed_frames_keep_their_payload() {
    use central_link_protocol::ticket_authority_feed::{
        AuthorityDelta, AuthorityFloor, TicketAuthorityRefusal,
    };
    let mut reach = ReachTracker::new(&["mint", "authority", "directory", "bindings"]);
    hegel::Hegel::new(|tc| {
        let n = tc.draw(gs::integers::<u64>());
        let id = uuid::Uuid::parse_str("01938a3e-7c2d-7a11-8b22-334455667741").unwrap();
        let sync_id = id.to_string().parse().unwrap();
        let flag = tc.draw(gs::integers::<u8>().max_value(1)) == 0;
        let reason = match tc.draw(gs::integers::<u8>().max_value(5)) {
            0 => MintRefusalReason::AlreadySpent,
            1 => MintRefusalReason::WaitingForFreshCredential,
            2 => MintRefusalReason::LoginRequired,
            3 => MintRefusalReason::RateLimited,
            4 => MintRefusalReason::TargetMismatch,
            _ => MintRefusalReason::ProviderUnavailable,
        };
        let refusal = MintBearerResponse::Refused {
            reason,
            retry_after_ms: Some(n),
            detail: n.to_string(),
        };
        let bytes = serde_json::to_vec(&refusal).unwrap();
        let MintBearerResponse::Refused {
            reason: got,
            retry_after_ms,
            detail,
        } = serde_json::from_slice(&bytes).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (got, retry_after_ms, detail),
            (reason, Some(n), n.to_string())
        );
        reach.mark("mint");
        roundtrip(match tc.draw(gs::integers::<u8>().max_value(3)) {
            0 => AuthorityBrokerFrame::SyncChunk {
                frame: RevocationSyncChunk {
                    sync_id,
                    snapshot_seq: n,
                    chunk_index: 0,
                    is_last_chunk: flag,
                    ticket_keys: vec![],
                    floors: vec![],
                },
            },
            1 => AuthorityBrokerFrame::Ready {
                frame: RevocationSyncReady {
                    sync_id,
                    last_stream_seq: n,
                    ready_durable_seq: n,
                },
            },
            2 => AuthorityBrokerFrame::Refused {
                frame: TicketAuthorityRefused {
                    sync_id,
                    reason: TicketAuthorityRefusal::Unavailable {},
                },
            },
            _ => AuthorityBrokerFrame::Push {
                frame: RevocationPush {
                    sync_id,
                    stream_seq: n,
                    delta: AuthorityDelta::Floor {
                        floor: AuthorityFloor::Organization {
                            revision: tc.draw(gs::integers::<i64>()),
                            admits: flag,
                        },
                    },
                },
            },
        });
        reach.mark("authority");
        let entry = BrokerPeerRecord {
            machine_id: id,
            organization_id: id,
            identity_key_id: id,
            algorithm: Algorithm::MlDsa65,
            serving_generation: n,
            ml_dsa65_public_key_base64: n.to_string(),
            udp_addr: "127.0.0.1:4567".parse().unwrap(),
            not_after_unix_ms: n,
        };
        roundtrip(match tc.draw(gs::integers::<u8>().max_value(4)) {
            0 => PeerDirectoryBrokerEvent::Snapshot {
                broker_epoch: id,
                cursor: n,
                entries: vec![entry],
            },
            1 => PeerDirectoryBrokerEvent::PeerIdentityChanged {
                broker_epoch: id,
                cursor: n,
                entry,
            },
            2 => PeerDirectoryBrokerEvent::PeerLeaseRenewed {
                broker_epoch: id,
                cursor: n,
                machine_id: id,
                serving_generation: n,
                identity_key_id: id,
                not_after_unix_ms: n,
            },
            3 => PeerDirectoryBrokerEvent::PeerWithdrawn {
                broker_epoch: id,
                cursor: n,
                machine_id: id,
            },
            _ => PeerDirectoryBrokerEvent::Refused {
                reason: FeedRefusal::Unauthorized,
                detail: n.to_string(),
            },
        });
        reach.mark("directory");
        let binding = Binding {
            service_id: id.to_string(),
            endpoint_id: "codex-local".into(),
            session_id: n.to_string(),
            workspace_id: flag.then_some(id),
            attachment_generation: n,
        };
        roundtrip(match tc.draw(gs::integers::<u8>().max_value(2)) {
            0 => WorkspaceBindingBrokerEvent::SnapshotChunk {
                broker_epoch: id,
                revision: n,
                chunk_index: 0,
                last: flag,
                bindings: vec![binding],
            },
            1 => WorkspaceBindingBrokerEvent::BindingChanged {
                broker_epoch: id,
                revision: n,
                binding,
            },
            _ => WorkspaceBindingBrokerEvent::Refused {
                reason: FeedRefusal::Unavailable,
                detail: n.to_string(),
            },
        });
        reach.mark("bindings");
    })
    .settings(campaign_settings("broker wire", 1000))
    .run();
    reach.assert_all_reached();
}
#[test]
fn manifest_rejects_tampering_and_rollback() {
    let (raw, sig, key) = signed_fixture();
    let mut reach = ReachTracker::new(&["signature", "floor", "trusted"]);
    hegel::Hegel::new(|tc| {
        let mut bytes = raw.clone();
        let mut floor = MIN_TUI_RELEASE_VERSION;
        let bucket = match tc.draw(gs::integers::<u8>().max_value(2)) {
            0 => {
                let at = tc.draw(gs::integers::<usize>().max_value(bytes.len() - 1));
                bytes[at] ^= tc.draw(gs::integers::<u8>().min_value(1));
                "signature"
            }
            1 => {
                floor = ReleaseVersion {
                    major: tc.draw(gs::integers::<u64>().min_value(1)),
                    minor: 0,
                    patch: 0,
                };
                "floor"
            }
            _ => "trusted",
        };
        let result = CdhashManifest::verify(&bytes, &sig, &key, floor);
        if bucket == "trusted" {
            assert_eq!(
                result.unwrap().pin("dev.shravansunder.agentstudio-gateway"),
                Some(&[0xab; 20])
            );
        } else {
            assert!(result.is_err());
        }
        reach.mark(bucket);
    })
    .settings(campaign_settings("manifest integrity", 1000))
    .run();
    reach.assert_all_reached();
}

use super::*;
use crate::{
    fixture_broker::{FixtureBroker, FixtureClock, FixtureConfig, FixtureEnrollment},
    peer_transport::FixtureUidAuthenticator,
};
use agentstudio_link_core::{LinkInstant, LinkSleep};
use agentstudio_test_support::{ManualLinkClock, ReachTracker, campaign_settings};
use hegel::generators as gs;
use std::{
    collections::{BTreeSet, VecDeque},
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::net::UnixListener;

const PERSON_LINK: &str =
    "wss://central.example/v1/organizations/01900000-0000-7000-8000-000000000002/ws/cli";

/// Ids whose last digit tells them apart, so a swapped field shows.
fn id(last: u8) -> Uuid {
    format!("01900000-0000-7000-8000-00000000000{last}")
        .parse()
        .unwrap()
}

fn enrollment() -> LocalEnrollment {
    LocalEnrollment {
        machine_id: id(1),
        organization_id: id(2),
        person_id: id(3),
        service_id: id(4),
        endpoint_ids: vec!["claude-local".into(), "codex-local".into()],
        person_link_url: Some(PERSON_LINK.into()),
    }
}

fn described(enrollment: LocalEnrollment) -> LocalEnrollmentReply {
    LocalEnrollmentReply::Described {
        machine_id: enrollment.machine_id,
        organization_id: enrollment.organization_id,
        person_id: enrollment.person_id,
        service_id: enrollment.service_id,
        endpoint_ids: enrollment.endpoint_ids,
        person_link_url: enrollment.person_link_url,
    }
}

fn private_root() -> tempfile::TempDir {
    let root = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    assert!(root.path().is_absolute());
    root
}

fn endpoint(root: &Path) -> BrokerEndpoint {
    BrokerEndpoint {
        path: root.join("broker.sock"),
        authenticator: Arc::new(FixtureUidAuthenticator),
    }
}

fn listen(root: &Path) -> UnixListener {
    let path = root.join("broker.sock");
    let listener = UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    listener
}

/// Takes one connection and its question.
async fn accept_question(listener: &UnixListener) -> tokio::net::UnixStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let request: BrokerOpeningRequest = read_control(&mut stream).await.unwrap();
    assert_eq!(
        request,
        BrokerOpeningRequest::DescribeLocalEnrollment {
            protocol_version: 1
        }
    );
    stream
}

fn fixture_enrollment() -> FixtureEnrollment {
    FixtureEnrollment {
        service: id(4),
        endpoint_ids: vec!["claude-local".into(), "codex-local".into()],
        person_link_url: Some(PERSON_LINK.into()),
    }
}

/// Runs `asking` against a Router that is enrolled as `enrollment`.
async fn with_fixture<T>(
    enrollment: Option<FixtureEnrollment>,
    asking: impl AsyncFnOnce(&Path) -> T,
) -> T {
    let root = private_root();
    let config = FixtureConfig {
        enrollment,
        machine: id(1),
        organization: id(2),
        person: id(3),
        url: String::new(),
        authorized_targets: BTreeSet::new(),
        bearers: VecDeque::new(),
        bindings: Vec::new(),
        floors: Vec::new(),
        keys: Vec::new(),
    };
    let clock = FixtureClock {
        now_ms: Box::new(|| 0),
        wait_ms: Box::new(|_| Box::pin(std::future::pending())),
    };
    let (broker, listeners) = FixtureBroker::bind(root.path(), config, clock).unwrap();
    tokio::select! {
        served = broker.serve(listeners) => panic!("the broker stopped: {served:?}"),
        answer = asking(root.path()) => answer,
    }
}

async fn ask_fixture(
    enrollment: Option<FixtureEnrollment>,
) -> Result<LocalEnrollment, EnrollmentDiscoveryError> {
    with_fixture(enrollment, async |root| {
        describe_local_enrollment(&endpoint(root), &ManualLinkClock::new()).await
    })
    .await
}

#[tokio::test]
async fn an_enrolled_router_describes_every_id_in_its_own_field() {
    let described = ask_fixture(Some(fixture_enrollment())).await.unwrap();

    assert_eq!(described, enrollment());
}

#[tokio::test]
async fn a_refusal_keeps_the_routers_reason() {
    let error = ask_fixture(None).await.unwrap_err();

    assert!(matches!(
        error,
        EnrollmentDiscoveryError::Refused {
            reason: FeedRefusal::Unavailable,
            detail,
        } if detail == "not enrolled"
    ));
}

#[tokio::test]
async fn another_protocol_version_learns_nothing() {
    for protocol_version in [0, 2] {
        let reply: LocalEnrollmentReply = with_fixture(Some(fixture_enrollment()), async |root| {
            let mut socket = endpoint(root).connect().await.unwrap();
            let request = BrokerOpeningRequest::DescribeLocalEnrollment { protocol_version };
            write_control(&mut socket, &request).await.unwrap();
            read_control(&mut socket).await.unwrap()
        })
        .await;

        assert!(matches!(
            reply,
            LocalEnrollmentReply::Refused {
                reason: FeedRefusal::ScopeMismatch,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn the_mint_socket_never_describes_the_enrollment() {
    let outcome = with_fixture(Some(fixture_enrollment()), async |root| {
        let mint = BrokerEndpoint {
            path: root.join("mint.sock"),
            ..endpoint(root)
        };
        describe_local_enrollment(&mint, &ManualLinkClock::new()).await
    })
    .await;

    assert!(matches!(
        outcome,
        Err(EnrollmentDiscoveryError::Exchange(_))
    ));
}

#[tokio::test]
async fn a_silent_router_is_given_exactly_five_seconds() {
    for (waited_ms, answered) in [(4_999, true), (5_000, false)] {
        let root = private_root();
        let listener = listen(root.path());
        let broker_endpoint = endpoint(root.path());
        let clock = ManualLinkClock::new();
        let router = async {
            let mut stream = accept_question(&listener).await;
            // The question is out, so the client is already waiting on this clock.
            clock.advance(Duration::from_millis(waited_ms));
            if answered {
                write_control(&mut stream, &described(enrollment()))
                    .await
                    .unwrap();
            }
            stream
        };

        let (outcome, _stream) =
            tokio::join!(describe_local_enrollment(&broker_endpoint, &clock), router);

        if answered {
            assert_eq!(outcome.unwrap(), enrollment());
        } else {
            assert!(matches!(outcome, Err(EnrollmentDiscoveryError::TimedOut)));
        }
    }
}

#[tokio::test]
async fn a_router_that_hangs_up_is_not_asked_again() {
    let root = private_root();
    let listener = listen(root.path());
    let broker_endpoint = endpoint(root.path());

    let clock = StartupClock::default();
    let (outcome, ()) = tokio::join!(await_local_enrollment(&broker_endpoint, &clock), async {
        drop(accept_question(&listener).await)
    });

    assert!(matches!(
        outcome,
        Err(EnrollmentDiscoveryError::Exchange(_))
    ));
}

/// The Router's socket, once the clock has bound it.
type StartedRouter = Arc<Mutex<Option<UnixListener>>>;

/// Retry waits pass at once and are recorded; the five-second answer limit never does.
#[derive(Clone, Default)]
struct StartupClock {
    waits: Arc<Mutex<Vec<Duration>>>,
    /// Binds the Router's socket here once this many waits have passed.
    router_starts: Option<(usize, Arc<Path>, StartedRouter)>,
}

impl LinkClock for StartupClock {
    fn now(&self) -> LinkInstant {
        LinkInstant::default()
    }
    fn now_unix_ms(&self) -> u64 {
        0
    }
    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        let wait = Duration::from_millis(at.as_millis());
        if wait == DESCRIBE_LIMIT {
            return Box::pin(std::future::pending());
        }
        let mut waits = self.waits.lock().unwrap();
        waits.push(wait);
        if let Some((after, root, listener)) = &self.router_starts
            && waits.len() == *after
        {
            *listener.lock().unwrap() = Some(listen(root));
        }
        Box::pin(std::future::ready(()))
    }
}

#[tokio::test]
async fn startup_waits_for_a_router_that_has_not_bound_its_socket() {
    let root = private_root();
    let broker_endpoint = endpoint(root.path());
    let bound = Arc::new(Mutex::new(None));
    let clock = StartupClock {
        router_starts: Some((2, root.path().into(), Arc::clone(&bound))),
        ..StartupClock::default()
    };
    let router = async {
        let listener = loop {
            if let Some(listener) = bound.lock().unwrap().take() {
                break listener;
            }
            tokio::task::yield_now().await;
        };
        let mut stream = accept_question(&listener).await;
        write_control(&mut stream, &described(enrollment()))
            .await
            .unwrap();
        std::future::pending::<()>().await;
    };

    // A startup that gives up early ends here too: the Router's side never ends by itself.
    let outcome = tokio::select! {
        outcome = await_local_enrollment(&broker_endpoint, &clock) => outcome,
        () = router => unreachable!(),
    };

    assert_eq!(outcome.unwrap(), enrollment());
    assert_eq!(*clock.waits.lock().unwrap(), STARTUP_RETRY_WAITS[..2]);
}

#[tokio::test]
async fn a_router_that_never_starts_ends_the_startup_after_the_last_wait() {
    let root = private_root();
    let clock = StartupClock::default();

    let error = await_local_enrollment(&endpoint(root.path()), &clock)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        EnrollmentDiscoveryError::Connect(error) if error.kind() == io::ErrorKind::NotFound
    ));
    assert_eq!(*clock.waits.lock().unwrap(), STARTUP_RETRY_WAITS);
}

#[tokio::test]
async fn a_loose_broker_socket_is_refused_without_a_retry() {
    let root = private_root();
    let _listener = listen(root.path());
    std::fs::set_permissions(
        root.path().join("broker.sock"),
        std::fs::Permissions::from_mode(0o666),
    )
    .unwrap();
    let clock = StartupClock::default();

    let error = await_local_enrollment(&endpoint(root.path()), &clock)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        EnrollmentDiscoveryError::Connect(error)
            if error.kind() == io::ErrorKind::PermissionDenied
    ));
    assert!(clock.waits.lock().unwrap().is_empty());
}

/// What a described enrollment must be refused for, from the contract, not from the code: the
/// first fault in reply order.
#[test]
fn a_described_enrollment_is_accepted_only_without_any_fault() {
    // The endpoints a Host serves today, in its order.
    const HOST_ENDPOINTS: [&str; 4] = [
        "claude-local",
        "codex-local",
        "antigravity-local",
        "cursor-local",
    ];
    let too_long = "e".repeat(65);
    let invalid_ids = ["", "Codex", "a_b", "9x", &too_long];
    let mut reach = ReachTracker::new(&[
        "accepted the Host's four with a person link",
        "accepted the Host's four without a person link",
        "accepted one endpoint",
        "accepted more than sixteen endpoints",
        "machine id",
        "organization id",
        "person id",
        "service id",
        "no endpoints",
        "invalid endpoint",
        "repeated endpoint",
    ]);
    hegel::Hegel::new(|tc| {
        // Half the draws carry no id fault, so the endpoint rules are reached too.
        let faulty_id = tc.draw(gs::integers::<usize>().max_value(7));
        let ids: Vec<Uuid> = (0_u8..4)
            .map(|index| {
                if usize::from(index) == faulty_id {
                    // Version 4, or version 7 without the RFC 4122 variant.
                    let text = if tc.draw(gs::integers::<u8>().max_value(1)) == 0 {
                        "01900000-0000-4000-8000-000000000001"
                    } else {
                        "01900000-0000-7000-c000-000000000001"
                    };
                    text.parse().unwrap()
                } else {
                    id(index + 1)
                }
            })
            .collect();
        let one_in_four = || tc.draw(gs::integers::<u8>().max_value(3)) == 0;
        let count = match tc.draw(gs::integers::<u8>().max_value(2)) {
            0 => HOST_ENDPOINTS.len(),
            1 => tc.draw(gs::integers::<usize>().max_value(3)),
            _ => tc.draw(gs::integers::<usize>().max_value(64)),
        };
        let mut endpoints: Vec<String> = HOST_ENDPOINTS
            .map(str::to_owned)
            .into_iter()
            .chain((5..).map(|number| format!("endpoint-{number}")))
            .take(count)
            .collect();
        let draw_place = |last| tc.draw(gs::integers::<usize>().max_value(last));
        let repeated = !endpoints.is_empty() && one_in_four();
        if repeated {
            let again = endpoints[draw_place(endpoints.len() - 1)].clone();
            endpoints.insert(draw_place(endpoints.len()), again);
        }
        let invalid = one_in_four();
        if invalid {
            let id = invalid_ids[draw_place(invalid_ids.len() - 1)].to_owned();
            endpoints.insert(draw_place(endpoints.len()), id);
        }
        let linked = tc.draw(gs::integers::<u8>().max_value(1)) == 0;
        let enrollment = LocalEnrollment {
            machine_id: ids[0],
            organization_id: ids[1],
            person_id: ids[2],
            service_id: ids[3],
            endpoint_ids: endpoints.clone(),
            person_link_url: linked.then(|| PERSON_LINK.to_owned()),
        };

        match checked_enrollment(described(enrollment.clone())) {
            Ok(accepted) => {
                assert!(faulty_id >= 4 && !endpoints.is_empty() && !invalid && !repeated);
                assert_eq!(accepted, enrollment);
                match (count, linked) {
                    (1, _) => reach.mark("accepted one endpoint"),
                    (4, true) => reach.mark("accepted the Host's four with a person link"),
                    (4, false) => reach.mark("accepted the Host's four without a person link"),
                    (17.., _) => reach.mark("accepted more than sixteen endpoints"),
                    _ => {}
                }
            }
            Err(EnrollmentDiscoveryError::NotUuidV7 { field }) => {
                let fields = ["machine id", "organization id", "person id", "service id"];
                assert_eq!(fields.get(faulty_id), Some(&field));
                reach.mark(field);
            }
            Err(EnrollmentDiscoveryError::NoEndpoints) => {
                assert!(faulty_id >= 4 && endpoints.is_empty());
                reach.mark("no endpoints");
            }
            Err(EnrollmentDiscoveryError::InvalidEndpoint) => {
                assert!(faulty_id >= 4 && invalid);
                reach.mark("invalid endpoint");
            }
            Err(EnrollmentDiscoveryError::RepeatedEndpoint) => {
                assert!(faulty_id >= 4 && repeated);
                reach.mark("repeated endpoint");
            }
            Err(other) => panic!("an unexpected refusal: {other}"),
        }
    })
    .settings(campaign_settings("described enrollments", 1000))
    .run();
    reach.assert_all_reached();
}

//! The address table over several machines against a plain map of what Central last said:
//! a session id names a session only together with its machine, so no list about one machine
//! ever changes another's.
use super::*;
use crate::remote::person_link_session_list::tests::summary;
use crate::session::gateway_scope::{GatewayScope, MachineScope, SessionRoutes};
use agentstudio_gateway_contract::session_contract::EndpointRef;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use central_link_protocol::person_link_rpc::PersonSessionState;
use hegel::{TestCase, generators as gs};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

/// The last machine is one no scope names.
const MACHINES: [&str; 3] = [
    "01938a3e-7c2d-7a11-8b22-334455667741",
    "01938a3e-7c2d-7a11-8b22-334455667742",
    "01938a3e-7c2d-7a11-8b22-334455667743",
];
const UNSERVED: usize = 2;
const SESSIONS: [&str; 3] = ["s1", "s2", "s3"];

fn target(machine: usize, session: usize) -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: format!("01900000-0000-7000-8000-00000000006{machine}"),
            endpoint_id: "claude-local".into(),
        },
        session_id: SESSIONS[session].into(),
    }
}

fn routes() -> SessionRoutes {
    let machines = (0..UNSERVED).map(|machine| {
        let scope = MachineScope {
            service_id: target(machine, 0).endpoint.service_id,
            endpoints: ["claude-local".into()].into(),
        };
        (MACHINES[machine].parse().unwrap(), scope)
    });
    SessionRoutes {
        scope: GatewayScope::multi_machine(machines.collect()).unwrap(),
    }
}

struct AddressMachine {
    table: ReplaceableLinkSessions,
    /// Each readable session's attachment generation, by machine and session.
    model: BTreeMap<(usize, usize), u64>,
    marks: Rc<RefCell<Vec<&'static str>>>,
}

#[hegel::state_machine]
impl AddressMachine {
    #[rule]
    fn take_a_list(&mut self, tc: TestCase) {
        let complete = tc.draw(gs::booleans());
        let mut listed = BTreeMap::new();
        for _ in 0..tc.draw(gs::integers::<usize>().max_value(5)) {
            let machine = tc.draw(gs::integers::<usize>().max_value(UNSERVED));
            let session = tc.draw(gs::integers::<usize>().max_value(SESSIONS.len() - 1));
            let generation = tc.draw(gs::integers::<usize>().min_value(1).max_value(9));
            let detached = tc.draw(gs::booleans());
            listed.insert((machine, session), (generation, detached));
        }
        let summaries: Vec<_> = listed
            .iter()
            .map(|(&(machine, session), &(generation, detached))| {
                let mut row = summary(generation, MACHINES[machine], SESSIONS[session]);
                if detached {
                    row.session_state = PersonSessionState::Detached;
                }
                row
            })
            .collect();

        self.table
            .replace_from_routed_machines(&routes(), &summaries, complete);

        let mut marks = self.marks.borrow_mut();
        if complete {
            if self.model.keys().any(|named| !listed.contains_key(named)) {
                marks.push("complete list drops what it leaves out");
            }
            self.model.clear();
        }
        for (&(machine, session), &(generation, detached)) in &listed {
            if machine == UNSERVED {
                marks.push("unserved machine passed over");
                continue;
            }
            let neighbour = (1 - machine, session);
            if !complete && self.model.contains_key(&neighbour) && !listed.contains_key(&neighbour)
            {
                marks.push("partial list keeps another machine's session of the same id");
            }
            if detached {
                if self.model.remove(&(machine, session)).is_some() {
                    marks.push("detached session loses its address");
                }
            } else {
                let generation = u64::try_from(generation).unwrap();
                self.model.insert((machine, session), generation);
            }
        }
    }

    #[invariant]
    fn every_session_is_addressed_as_central_last_named_it(&self, _: TestCase) {
        for (machine, machine_id) in MACHINES.iter().enumerate() {
            for (session, session_id) in SESSIONS.iter().enumerate() {
                let expected = self.model.get(&(machine, session)).map(|&history| {
                    let link = LinkSessionRef {
                        session_id: (*session_id).into(),
                        history,
                    };
                    (machine_id.parse().unwrap(), link)
                });
                let target = target(machine, session);
                assert_eq!(self.table.machine_and_link_session(&target), expected);
                assert_eq!(
                    self.table.link_session(&target),
                    expected.map(|(_, link)| link)
                );
            }
        }
        assert_eq!(self.table.readable_sessions().len(), self.model.len());
    }
}

#[test]
fn one_machines_list_never_moves_another_machines_session() {
    let mut reach = ReachTracker::new(&[
        "complete list drops what it leaves out",
        "partial list keeps another machine's session of the same id",
        "detached session loses its address",
        "unserved machine passed over",
    ]);
    hegel::Hegel::new(|tc| {
        let marks = Rc::new(RefCell::new(Vec::new()));
        let machine = AddressMachine {
            table: ReplaceableLinkSessions::default(),
            model: BTreeMap::new(),
            marks: marks.clone(),
        };
        hegel::stateful::machine(machine).steps(12).run(tc);
        for label in marks.borrow().iter() {
            reach.mark(label);
        }
    })
    .settings(campaign_settings("multi-machine addresses", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

#[test]
fn a_partial_list_naming_s1_on_one_machine_leaves_the_others_s1_readable() {
    let table = ReplaceableLinkSessions::default();
    let both = [summary(1, MACHINES[0], "s1"), summary(2, MACHINES[1], "s1")];
    table.replace_from_routed_machines(&routes(), &both, true);

    table.replace_from_routed_machines(&routes(), &[summary(5, MACHINES[1], "s1")], false);

    let history = |machine| {
        table
            .machine_and_link_session(&target(machine, 0))
            .map(|(_, link)| link.history)
    };
    assert_eq!([history(0), history(1)], [Some(1), Some(5)]);
}

/// The config names no machine, so a router cannot send such a session anywhere until
/// Central lists it.
#[test]
fn a_session_only_the_config_named_has_a_link_address_and_no_machine() {
    let seeded = LinkSessionRef {
        session_id: "s1".into(),
        history: 7,
    };
    let table = ReplaceableLinkSessions::new([(target(0, 0), seeded.clone())]);
    assert_eq!(table.link_session(&target(0, 0)), Some(seeded));
    assert_eq!(table.machine_and_link_session(&target(0, 0)), None);

    table.replace_from_routed_machines(&routes(), &[summary(8, MACHINES[0], "s1")], false);

    let (machine, link) = table.machine_and_link_session(&target(0, 0)).unwrap();
    assert_eq!(machine, MACHINES[0].parse().unwrap());
    assert_eq!(link.history, 8);
}

#[test]
fn directory_coverage_and_confirmations_survive_one_page_merges() {
    use agentstudio_link_core::LinkClock;
    use agentstudio_test_support::ManualLinkClock;
    use serde_json::json;
    let mut reached = ReachTracker::new(&[
        "cold catchup",
        "complete catchup",
        "stale_complete_catchup_restores_complete",
        "stale_partial_catchup_stays_partial",
        "full",
        "failed",
        "stale",
        "created",
        "forked",
        "archived",
        "evicted",
        "late walk",
    ]);
    hegel::Hegel::new(|tc| {
        let table = ReplaceableLinkSessions::default();
        table.start_loading();
        let clock = ManualLinkClock::new();
        let machine = tc.draw(gs::integers::<usize>().max_value(1));
        let id = MACHINES[machine].parse::<MachineId>().unwrap();
        let parent = target(machine, 0);
        let child = target(machine, 1);
        let unknown = target(machine, 2);
        let mut coverage = DirectoryLoadState::Loading;
        let mut present = [false; 2];
        let mut removed = [false; 2];
        let mut archived = false;
        for _ in 0..tc.draw(gs::integers::<usize>().min_value(1).max_value(20)) {
            let prior = coverage;
            let mutation = tc.draw(gs::integers::<u8>().max_value(3));
            let fail = tc.draw(gs::booleans());
            let complete = tc.draw(gs::booleans());
            let mut protected = [false; 2];
            let mut marks = Vec::new();
            table.begin_walk();
            match mutation {
                1 if !present[0] => {
                    let central = summary(1, MACHINES[machine], SESSIONS[0]).central_session_id;
                    table.upsert_created(parent.clone(), id.clone(), Some(central.clone()));
                    assert_eq!(table.central_session_id(&parent), Some(central));
                    protected[0] = true;
                    marks.push("created");
                }
                2 if present[0] && !archived && !present[1] => {
                    let central = summary(2, MACHINES[machine], SESSIONS[1]).central_session_id;
                    let fork = json!({
                        "kind":"forked",
                        "child":{"sessionId":child.session_id, "centralSessionId":central}
                    });
                    table.record_ending(&parent, &fork, clock.now_unix_ms());
                    assert_eq!(table.central_session_id(&child), Some(central));
                    protected[1] = true;
                    marks.push("forked");
                }
                3 if present[0] => {
                    table.record_ending(&parent, &json!({"kind":"archived"}), clock.now_unix_ms());
                    archived = true;
                    protected[0] = true;
                    marks.push("archived");
                }
                _ => {}
            }
            for index in 0..2 {
                if protected[index] {
                    present[index] = true;
                    removed[index] = false;
                }
            }
            // The remote snapshot predates this step's confirmations. It omits
            // both local sessions. Only a complete walk can prove eviction.
            if fail {
                table.fail_walk();
                coverage = match prior {
                    DirectoryLoadState::Complete => {
                        DirectoryLoadState::Stale { was_complete: true }
                    }
                    DirectoryLoadState::Stale { .. } => prior,
                    _ if present.contains(&true) => DirectoryLoadState::Stale {
                        was_complete: false,
                    },
                    _ => DirectoryLoadState::Failed,
                };
                marks.push(if coverage == DirectoryLoadState::Failed {
                    "failed"
                } else {
                    "stale"
                });
            } else {
                let anchors = if complete {
                    CentralAnchorUpdate::Replace
                } else {
                    CentralAnchorUpdate::Keep
                };
                table.replace_from_machines(
                    &routes(),
                    |_| true,
                    &[],
                    complete,
                    Some(vec![]),
                    anchors,
                );
                if complete {
                    for index in 0..2 {
                        if present[index] && !protected[index] {
                            present[index] = false;
                            removed[index] = true;
                            marks.push("evicted");
                        }
                    }
                    archived &= present[0];
                    coverage = DirectoryLoadState::Complete;
                    marks.push("full");
                    if protected.contains(&true) {
                        marks.push("late walk");
                    }
                } else {
                    coverage = match prior {
                        DirectoryLoadState::Stale { was_complete: true } => {
                            marks.push("stale_complete_catchup_restores_complete");
                            DirectoryLoadState::Complete
                        }
                        DirectoryLoadState::Stale {
                            was_complete: false,
                        } => {
                            marks.push("stale_partial_catchup_stays_partial");
                            DirectoryLoadState::Partial
                        }
                        DirectoryLoadState::Complete => {
                            marks.push("complete catchup");
                            DirectoryLoadState::Complete
                        }
                        DirectoryLoadState::Loading
                        | DirectoryLoadState::Failed
                        | DirectoryLoadState::Partial => {
                            marks.push("cold catchup");
                            DirectoryLoadState::Partial
                        }
                    };
                }
            }
            let (rows, state) = table.cached();
            assert_eq!(state, coverage);
            let absent = if coverage == DirectoryLoadState::Complete {
                AddressLookup::Denied
            } else {
                AddressLookup::DirectoryLoading
            };
            assert_eq!(table.lookup_state(&unknown), absent);
            assert_eq!(rows.len(), present.iter().filter(|p| **p).count());
            for (index, session) in [&parent, &child].into_iter().enumerate() {
                let expected = if present[index] {
                    let row = rows
                        .iter()
                        .find(|r| {
                            r.session_id == session.session_id && r.machine_id == MACHINES[machine]
                        })
                        .unwrap();
                    assert_eq!(row.endpoint.as_ref(), Some(&session.endpoint));
                    assert_eq!(
                        row.session_state.as_deref(),
                        Some(if archived && index == 0 {
                            "ended"
                        } else {
                            "active"
                        })
                    );
                    AddressLookup::Known(LinkSessionRef {
                        session_id: session.session_id.clone(),
                        history: 1,
                    })
                } else if removed[index] {
                    AddressLookup::Denied
                } else {
                    absent.clone()
                };
                assert_eq!(table.lookup_state(session), expected);
            }
            for mark in marks {
                reached.mark(mark);
            }
        }
    })
    .settings(campaign_settings(
        "directory coverage and confirmations",
        1000,
    ))
    .run();
    eprintln!("{reached:?}");
    reached.assert_all_reached();
}

#[test]
fn central_confirmed_anchors_exclude_local_and_unbridged_updates() {
    use agentstudio_link_core::LinkClock;
    use agentstudio_test_support::ManualLinkClock;
    use serde_json::json;
    let mut reached = ReachTracker::new(&[
        "replace",
        "replace evicts unseen",
        "extend",
        "keep",
        "unserved ignored",
        "detached anchor",
        "local create",
        "local fork",
        "local archive",
        "fail walk",
        "routed wrapper",
        "summary wrapper",
    ]);
    hegel::Hegel::new(|tc| {
        let table = ReplaceableLinkSessions::default();
        table.start_loading();
        let clock = ManualLinkClock::new();
        let mut expected = HashSet::<(MachineId, String)>::new();
        let routes = routes();
        for _ in 0..tc.draw(gs::integers::<usize>().min_value(1).max_value(20)) {
            let op = tc.draw(gs::integers::<u8>().max_value(5));
            match op {
                0..=2 => {
                    let anchors = match op {
                        0 => CentralAnchorUpdate::Replace,
                        1 => CentralAnchorUpdate::Extend,
                        _ => CentralAnchorUpdate::Keep,
                    };
                    let complete = anchors == CentralAnchorUpdate::Replace;
                    let filtered = anchors == CentralAnchorUpdate::Keep && tc.draw(gs::booleans());
                    let mut summaries = Vec::new();
                    let mut served_pairs = HashSet::new();
                    for _ in 0..tc.draw(gs::integers::<usize>().max_value(5)) {
                        let machine = tc.draw(gs::integers::<usize>().max_value(UNSERVED));
                        let session = tc.draw(gs::integers::<usize>().max_value(SESSIONS.len() - 1));
                        let generation = tc.draw(gs::integers::<usize>().min_value(1).max_value(9));
                        let mut row = summary(generation, MACHINES[machine], SESSIONS[session]);
                        let detached = tc.draw(gs::booleans());
                        if detached {
                            row.session_state = PersonSessionState::Detached;
                        }
                        if machine == UNSERVED {
                            reached.mark("unserved ignored");
                        } else {
                            if detached && anchors != CentralAnchorUpdate::Keep {
                                reached.mark("detached anchor");
                            }
                            served_pairs.insert((
                                MACHINES[machine].parse().unwrap(),
                                SESSIONS[session].to_owned(),
                            ));
                        }
                        summaries.push(row);
                    }
                    table.begin_walk();
                    let wrapper = if anchors != CentralAnchorUpdate::Extend {
                        tc.draw(gs::integers::<u8>().max_value(2))
                    } else {
                        0
                    };
                    match wrapper {
                        1 => {
                            table.replace_from_routed_machines(&routes, &summaries, complete);
                            reached.mark("routed wrapper");
                        }
                        2 => {
                            let one: MachineId = MACHINES[0].parse().unwrap();
                            served_pairs.retain(|(m, _)| m == &one);
                            table.replace_from_summaries(&routes, &one, &summaries, complete);
                            reached.mark("summary wrapper");
                        }
                        _ => {
                            table.replace_from_machines(
                                &routes,
                                |m| routes.serves_machine(m),
                                &summaries,
                                complete,
                                (!filtered).then_some(Vec::new()),
                                anchors,
                            );
                        }
                    }
                    match anchors {
                        CentralAnchorUpdate::Replace => {
                            if expected.iter().any(|pair| !served_pairs.contains(pair)) {
                                reached.mark("replace evicts unseen");
                            }
                            expected = served_pairs;
                            reached.mark("replace");
                        }
                        CentralAnchorUpdate::Extend => {
                            if !served_pairs.is_empty() && !expected.is_empty() {
                                reached.mark("extend");
                            }
                            expected.extend(served_pairs);
                        }
                        CentralAnchorUpdate::Keep => {
                            if !served_pairs.is_empty() {
                                reached.mark("keep");
                            }
                        }
                    }
                }
                3 => {
                    let machine = tc.draw(gs::integers::<usize>().max_value(1));
                    let session = tc.draw(gs::integers::<usize>().max_value(SESSIONS.len() - 1));
                    let id = MACHINES[machine].parse::<MachineId>().unwrap();
                    let central = summary(1, MACHINES[machine], SESSIONS[session]).central_session_id;
                    table.upsert_created(target(machine, session), id, Some(central));
                    reached.mark("local create");
                }
                4 => {
                    let machine = tc.draw(gs::integers::<usize>().max_value(1));
                    let parent = target(machine, 0);
                    let child = target(machine, 1);
                    if tc.draw(gs::booleans()) {
                        let central = summary(2, MACHINES[machine], SESSIONS[1]).central_session_id;
                        table.record_ending(
                            &parent,
                            &json!({"kind":"forked","child":{"sessionId":child.session_id,"centralSessionId":central}}),
                            clock.now_unix_ms(),
                        );
                        if table.link_session(&child).is_some() {
                            reached.mark("local fork");
                        }
                    } else {
                        table.record_ending(
                            &parent,
                            &json!({"kind":"archived"}),
                            clock.now_unix_ms(),
                        );
                        if table.link_session(&parent).is_some() {
                            reached.mark("local archive");
                        }
                    }
                }
                _ => {
                    table.begin_walk();
                    table.fail_walk();
                    reached.mark("fail walk");
                }
            }
            assert_eq!(table.known_addresses(), expected);
        }
    })
    .settings(campaign_settings("central confirmed anchors", 1000))
    .run();
    eprintln!("{reached:?}");
    reached.assert_all_reached();
}

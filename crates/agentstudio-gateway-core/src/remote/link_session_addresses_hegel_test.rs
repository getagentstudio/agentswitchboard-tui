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

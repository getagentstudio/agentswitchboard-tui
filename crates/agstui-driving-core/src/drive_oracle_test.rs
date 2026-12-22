//! Specify expected snapshots alongside generated stimuli, independently of the reducer.
//! Each queue preserves local causality. Hegel chooses which queue advances next.
use crate::{
    ApprovalSlot, BodyRangeState, CapabilitiesSlot, DecisionKey, DriveEffect as Effect,
    DriveEvent as Event, DrivingCore, PendingCreate, PendingDecision, SessionListViewState,
    TrackedCommand,
    fixtures::{other, target},
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::SessionCreateReply, session_contract::SessionRef,
    session_focus_wire::SessionFocusResult,
};
use std::{collections::BTreeMap, time::Duration};

pub const COMMAND: Duration = Duration::from_secs(15);
pub const METADATA: Duration = Duration::from_secs(65);
pub const LIST: Duration = Duration::from_secs(25);

#[derive(Default)]
pub struct Model {
    pub commands: BTreeMap<String, TrackedCommand>,
    pub ranges: BTreeMap<String, BodyRangeState>,
    pub approvals: Option<ApprovalSlot>,
    pub refresh_generations: Vec<u64>,
    pub extra_label: Option<&'static str>,
    pub decisions: BTreeMap<DecisionKey, PendingDecision>,
    pub creates: BTreeMap<String, PendingCreate>,
    pub created: Option<SessionCreateReply>,
    pub capabilities: Option<CapabilitiesSlot>,
    pub list: Option<SessionListViewState>,
    pub focus: Option<SessionRef>,
    pub ack: Option<Result<SessionFocusResult, String>>,
}
impl Model {
    pub fn check(&self, core: &DrivingCore) {
        assert_eq!(core.commands(), &self.commands);
        assert_eq!(core.body_ranges(), &self.ranges);
        assert_eq!(core.approvals(&target()), self.approvals.as_ref());
        assert_eq!(core.pending_decisions(), &self.decisions);
        assert_eq!(core.pending_creates(), &self.creates);
        assert_eq!(core.create_result("new"), self.created.as_ref());
        assert_eq!(core.capabilities(&target()), self.capabilities.as_ref());
        assert_eq!(
            core.session_list(),
            self.list.as_ref().unwrap_or(&SessionListViewState::Idle)
        );
        assert_eq!(core.active_focus(), self.focus.as_ref());
        assert_eq!(core.focus_result(), self.ack.as_ref());
        assert_eq!(core.approvals(&other()), None);
        assert_eq!(core.capabilities(&other()), None);
    }
}

type Stimulus = Box<dyn FnOnce(&mut Model) -> (Event, Option<Effect>)>;

pub struct Step {
    stimulus: Stimulus,
    effect: Option<Effect>,
    label: &'static str,
}
impl Step {
    pub fn new(
        event: Event,
        label: &'static str,
        update: impl FnOnce(&mut Model) + 'static,
    ) -> Self {
        Self::dynamic(label, move |model| {
            update(model);
            (event, None)
        })
    }

    pub fn dynamic(
        label: &'static str,
        stimulus: impl FnOnce(&mut Model) -> (Event, Option<Effect>) + 'static,
    ) -> Self {
        Self {
            stimulus: Box::new(stimulus),
            label,
            effect: None,
        }
    }
    /// The full snapshot must survive a stale or mismatched completion unchanged.
    pub fn ignored(event: Event, label: &'static str) -> Self {
        Self::new(event, label, |_| {})
    }

    pub fn emits(mut self, effect: Effect) -> Self {
        self.effect = Some(effect);
        self
    }
    pub fn run(self, model: &mut Model, core: &mut DrivingCore) -> &'static str {
        let (event, dynamic_effect) = (self.stimulus)(model);
        let effects = core.apply(event);
        assert_eq!(
            effects.as_slice(),
            dynamic_effect.or(self.effect).as_slice(),
            "{}",
            self.label
        );
        model.check(core);
        self.label
    }
}

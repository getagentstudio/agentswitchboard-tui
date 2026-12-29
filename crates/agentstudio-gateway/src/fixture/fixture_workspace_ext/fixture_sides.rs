//! In-memory Router replies for the daily gateway fixture.
use super::{
    ClientTool as Tool, FixtureWorkspaceExt, SECOND, SECOND_WORKSPACE, SessionRef,
    SessionSourceError, WORKSPACE,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    KeptSession, SideDispose, SideFork, SideKeep,
    side_question::{
        SideQuestionFailureReason as Failure, SideQuestionRefusalReason as Refusal,
        SideQuestionReply as Reply,
    },
};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct SideSessions {
    questions: HashMap<(SessionRef, String), Reply>,
    leases: HashMap<String, Lease>,
}

struct Lease {
    parent: SessionRef,
    fork: SideFork,
    state: Ownership,
}
#[derive(PartialEq)]
enum Ownership {
    Temporary,
    Kept,
    Disposed,
}

impl SideSessions {
    pub(super) fn kept(&self) -> impl Iterator<Item = (&str, &'static str)> {
        self.leases
            .values()
            .filter(|l| l.state == Ownership::Kept)
            .map(|l| {
                (
                    l.fork.child.session_id.as_str(),
                    if l.parent.session_id == SECOND {
                        SECOND_WORKSPACE
                    } else {
                        WORKSPACE
                    },
                )
            })
    }
}

// Scripted inputs belong only to the fixture. A normal question completes on status.
fn scripted(question: &str) -> Reply {
    match question {
        "notOfferedByAgent" => Reply::Refused {
            reason: Refusal::NotOfferedByAgent,
        },
        "chatNotLoaded" => Reply::Refused {
            reason: Refusal::ChatNotLoaded,
        },
        "busy" => Reply::Refused {
            reason: Refusal::Busy,
        },
        "timedOut" => Reply::Failed {
            reason: Failure::TimedOut,
        },
        "endedUnknown" => Reply::Failed {
            reason: Failure::EndedUnknown,
        },
        "providerFailed" => Reply::Failed {
            reason: Failure::ProviderFailed,
        },
        _ => Reply::Running,
    }
}

impl FixtureWorkspaceExt {
    pub(super) fn answer_side(&self, tool: Tool) -> Result<Value, SessionSourceError> {
        let mut sides = self
            .sides
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let refused = || json!({"kind":"refused"});
        let cancelling = matches!(tool, Tool::SessionSideQuestionCancel { .. });
        let keeping = matches!(tool, Tool::SessionSideKeep { .. });
        Ok(match tool {
            Tool::SessionSideQuestion {
                target,
                request_id,
                question,
            } => {
                self.source.session_named(&target)?;
                json!(
                    sides
                        .questions
                        .entry((target, request_id))
                        .or_insert_with(|| scripted(&question))
                )
            }
            Tool::SessionSideQuestionCancel { target, request_id }
            | Tool::SessionSideQuestionStatus { target, request_id } => {
                let Some(reply) = sides.questions.get_mut(&(target, request_id)) else {
                    return Ok(json!(Reply::Failed {
                        reason: Failure::EndedUnknown
                    }));
                };
                if *reply == Reply::Running {
                    *reply = if cancelling {
                        Reply::Failed {
                            reason: Failure::Cancelled,
                        }
                    } else {
                        Reply::Answered {
                            text: "Daily fixture side answer".into(),
                        }
                    };
                }
                json!(reply)
            }
            Tool::SessionSideFork { target, request_id } => {
                if let Some(lease) = sides.leases.get(&request_id) {
                    return Ok(
                        if lease.parent == target && lease.state != Ownership::Disposed {
                            json!(lease.fork)
                        } else {
                            refused()
                        },
                    );
                }
                if self.source.session_named(&target)?.archived()
                    || sides
                        .leases
                        .values()
                        .any(|l| l.fork.child == target && l.state != Ownership::Kept)
                {
                    return Ok(refused());
                }
                let child = SessionRef {
                    endpoint: target.endpoint.clone(),
                    session_id: format!("ses_daily_side_{request_id}"),
                };
                self.source
                    .register_child(&child.session_id, self.clock.clone(), None)?;
                let fork = SideFork {
                    child,
                    lease_id: format!("fixture-{request_id}"),
                };
                sides.leases.insert(
                    request_id,
                    Lease {
                        parent: target,
                        fork: fork.clone(),
                        state: Ownership::Temporary,
                    },
                );
                json!(fork)
            }
            Tool::SessionSideKeep {
                target, lease_id, ..
            }
            | Tool::SessionSideDispose {
                target, lease_id, ..
            } => {
                let Some(lease) = sides
                    .leases
                    .values_mut()
                    .find(|l| l.fork.child == target && l.fork.lease_id == lease_id)
                else {
                    return Ok(refused());
                };
                match (&lease.state, keeping) {
                    (Ownership::Kept, false) | (Ownership::Disposed, true) => refused(),
                    (_, true) => {
                        lease.state = Ownership::Kept;
                        json!(SideKeep {
                            kept: KeptSession { session: target }
                        })
                    }
                    (_, false) => {
                        self.source.discard_side_child(&target.session_id);
                        lease.state = Ownership::Disposed;
                        json!(SideDispose { disposed: true })
                    }
                }
            }
            _ => return Err(SessionSourceError::Denied),
        })
    }
}

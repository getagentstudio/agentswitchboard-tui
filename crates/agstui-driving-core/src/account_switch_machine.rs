//! One attachment owns one picker. Only effects may cross the gateway.
use agentstudio_gateway_contract::session_commands_ext_wire::{
    AccountEligibility as Eligibility, AccountStateChangedPayload, AccountSwitchPhase,
    AccountSwitchRefusalCode as Code, AccountSwitchTiming as Timing,
    AccountSwitchWarning as Warning, SessionAccountOption, SessionAccountOptions as Options,
    SessionAccountSwitchOutcome as Outcome, SessionAccountSwitchState as View,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountReply<T> {
    Answer(T),
    OlderRouter,
    Unavailable,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrySwitchRequest {
    pub request_id: String,
    pub target_profile_id: String,
    pub timing: Timing,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountSwitchUiState {
    Closed,
    LoadingOptions {
        generation: u64,
    },
    Choosing {
        options: Box<Options>,
        selected_profile_id: Option<String>,
        timing: Timing,
    },
    ConfirmingWarnings {
        options: Box<Options>,
        target_profile_id: String,
        target_label: String,
        timing: Timing,
        warnings: Vec<Warning>,
    },
    Submitting {
        request: RetrySwitchRequest,
    },
    InProgress {
        switch_id: String,
        target_profile_id: String,
        timing: Option<Timing>,
        phase: AccountSwitchPhase,
        warnings: Vec<Warning>,
    },
    RollbackPending {
        switch_id: String,
        request_id: String,
        from_profile_id: String,
        to_profile_id: String,
        timing: Option<Timing>,
        reason: String,
    },
    Stalled {
        target_profile_id: String,
    },
    WaitingForLock,
    Unavailable {
        reason: Option<Code>,
    },
    OlderRouter,
    Error {
        message: &'static str,
        retry_request: Option<RetrySwitchRequest>,
    },
}

#[derive(Debug, Clone)]
pub enum AccountSwitchEvent {
    OpenRequested {
        generation: u64,
    },
    OptionsAnswered {
        generation: u64,
        reply: AccountReply<Box<Options>>,
    },
    SelectProfile {
        profile_id: String,
    },
    SelectTiming {
        timing: Timing,
    },
    RequestSwitch {
        request_id: String,
    },
    ConfirmWarnings {
        request_id: String,
    },
    CancelConfirmation,
    SwitchAnswered {
        request_id: String,
        reply: AccountReply<Outcome>,
    },
    FollowStateChanged(AccountStateChangedPayload),
    UseCancelAndContinue {
        request_id: String,
    },
    RetryUncertain,
    RetryRollback,
    CloseRequested,
    SessionChanged,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoticeTone {
    Success,
    Info,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountSwitchEffect {
    FetchOptions {
        generation: u64,
    },
    SubmitSwitch {
        request_id: String,
        target_profile_id: String,
        timing: Timing,
    },
    RefreshCapabilities,
    ShowNotice {
        tone: NoticeTone,
        text: &'static str,
    },
    CloseDialog,
}
use AccountSwitchEffect as Effect;
use AccountSwitchEvent as Event;
use AccountSwitchUiState as State;
#[cfg(test)]
#[path = "account_switch_machine_test.rs"]
mod tests;
type Step = (State, Vec<Effect>);
fn stay(state: State) -> Step {
    (state, vec![])
}
fn submit(request: RetrySwitchRequest) -> Step {
    let effect = Effect::SubmitSwitch {
        request_id: request.request_id.clone(),
        target_profile_id: request.target_profile_id.clone(),
        timing: request.timing,
    };
    (State::Submitting { request }, vec![effect])
}
pub fn selectable(row: &SessionAccountOption) -> bool {
    !row.is_current
        && !matches!(
            row.eligibility,
            Eligibility::Disabled | Eligibility::AuthRequired
        )
}
fn warnings(row: &SessionAccountOption) -> Vec<Warning> {
    let mut result = vec![];
    let quota = row.quota_summary.as_ref();
    if quota.is_none_or(|q| q.stale) {
        result.push(Warning::QuotaReadingStale);
    }
    match row.eligibility {
        Eligibility::Exhausted { reset_at_ms } => {
            result.push(Warning::QuotaExhausted { reset_at_ms })
        }
        Eligibility::Cooldown { until_ms } => result.push(Warning::AccountInCooldown { until_ms }),
        Eligibility::FloorProtected => {
            if let Some(q) = quota
                && let Some(floor_basis_points) = q.floor_basis_points
            {
                result.push(Warning::BelowWeeklyFloor {
                    remaining_basis_points: q.remaining_basis_points,
                    floor_basis_points,
                });
            } else if result.is_empty() {
                result.push(Warning::QuotaReadingStale);
            }
        }
        _ => {}
    }
    result
}
fn progress(state: State, view: View) -> Step {
    match view {
        View::Idle => stay(state),
        View::Switching {
            switch_id,
            target_profile_id,
            phase,
        } => {
            let (timing, warnings) = match state {
                State::Submitting { request }
                | State::Error {
                    retry_request: Some(request),
                    ..
                } if request.target_profile_id == target_profile_id => {
                    (Some(request.timing), vec![])
                }
                State::InProgress {
                    switch_id: id,
                    timing,
                    warnings,
                    ..
                } if id == switch_id => (timing, warnings),
                State::RollbackPending {
                    switch_id: id,
                    timing,
                    ..
                } if id == switch_id => (timing, vec![]),
                _ => (None, vec![]),
            };
            stay(State::InProgress {
                switch_id,
                target_profile_id,
                timing,
                phase,
                warnings,
            })
        }
        View::RollbackPending {
            switch_id,
            request_id,
            from_profile_id,
            to_profile_id,
            reason,
        } => {
            let timing = match state {
                State::Submitting { request }
                | State::Error {
                    retry_request: Some(request),
                    ..
                } if request.request_id == request_id => Some(request.timing),
                State::InProgress {
                    switch_id: id,
                    timing,
                    ..
                }
                | State::RollbackPending {
                    switch_id: id,
                    timing,
                    ..
                } if id == switch_id => timing,
                _ => None,
            };
            stay(State::RollbackPending {
                switch_id,
                request_id,
                from_profile_id,
                to_profile_id,
                timing,
                reason,
            })
        }
    }
}
fn finished(tone: NoticeTone, text: &'static str) -> Step {
    (
        State::Closed,
        vec![
            Effect::RefreshCapabilities,
            Effect::ShowNotice { tone, text },
            Effect::CloseDialog,
        ],
    )
}
fn outcome(state: State, reply: Outcome) -> Step {
    let target = match &state {
        State::Submitting { request } => Some(request.target_profile_id.clone()),
        State::InProgress {
            target_profile_id, ..
        } => Some(target_profile_id.clone()),
        _ => None,
    };
    match reply {
        Outcome::Switched { .. } => finished(NoticeTone::Success, "Account switched."),
        Outcome::RolledBack { .. } => finished(NoticeTone::Info, "Restored the original account."),
        Outcome::WaitingForLock { .. } => stay(State::WaitingForLock),
        Outcome::Refused {
            code: Code::TurnStalledUseCancelAndContinue,
        } if target.is_some() => stay(State::Stalled {
            target_profile_id: target.unwrap_or_default(),
        }),
        Outcome::Refused { code } => stay(State::Unavailable { reason: Some(code) }),
        Outcome::Accepted {
            switch_id,
            phase,
            warnings,
        } => {
            let timing = match state {
                State::Submitting { request } => Some(request.timing),
                _ => None,
            };
            stay(State::InProgress {
                switch_id,
                target_profile_id: target.unwrap_or_default(),
                timing,
                phase,
                warnings,
            })
        }
        Outcome::RollbackPending { switch_id, reason } => match state {
            State::Submitting { request } => stay(State::RollbackPending {
                switch_id,
                reason,
                request_id: request.request_id,
                to_profile_id: request.target_profile_id,
                from_profile_id: String::new(),
                timing: Some(request.timing),
            }),
            other => stay(other),
        },
    }
}
pub fn transition(state: State, event: Event) -> Step {
    match (state, event) {
        (_, Event::SessionChanged | Event::CloseRequested) => {
            (State::Closed, vec![Effect::CloseDialog])
        }
        (_, Event::OpenRequested { generation }) => (
            State::LoadingOptions { generation },
            vec![Effect::FetchOptions { generation }],
        ),
        (
            State::LoadingOptions { generation },
            Event::OptionsAnswered {
                generation: id,
                reply,
            },
        ) if generation == id => match reply {
            AccountReply::OlderRouter => stay(State::OlderRouter),
            AccountReply::Unavailable | AccountReply::Uncertain => {
                stay(State::Unavailable { reason: None })
            }
            AccountReply::Answer(options) => {
                if options.switch_state != View::Idle {
                    return progress(State::Closed, options.switch_state);
                }
                if !options.can_switch_in_place || options.unavailable_reason.is_some() {
                    return stay(State::Unavailable {
                        reason: options.unavailable_reason,
                    });
                }
                let timing = if options.turn_stalled_on_quota {
                    Timing::CancelActiveTurnAndContinue
                } else {
                    Timing::AtTurnEnd
                };
                stay(State::Choosing {
                    options,
                    selected_profile_id: None,
                    timing,
                })
            }
        },
        (
            State::Choosing {
                options, timing, ..
            },
            Event::SelectProfile { profile_id },
        ) => {
            let selected_profile_id = options
                .accounts
                .iter()
                .any(|r| r.profile_id == profile_id && selectable(r))
                .then_some(profile_id);
            stay(State::Choosing {
                options,
                selected_profile_id,
                timing,
            })
        }
        (
            State::Choosing {
                options,
                selected_profile_id,
                ..
            },
            Event::SelectTiming { timing },
        ) if options.turn_active && options.supported_timings.contains(&timing) => {
            stay(State::Choosing {
                options,
                selected_profile_id,
                timing,
            })
        }
        (
            State::Choosing {
                options,
                selected_profile_id: Some(target_profile_id),
                timing,
            },
            Event::RequestSwitch { request_id },
        ) => {
            let Some(row) = options
                .accounts
                .iter()
                .find(|r| r.profile_id == target_profile_id && selectable(r))
            else {
                return stay(State::Choosing {
                    options,
                    selected_profile_id: None,
                    timing,
                });
            };
            let warnings = warnings(row);
            if warnings.is_empty() {
                submit(RetrySwitchRequest {
                    request_id,
                    target_profile_id,
                    timing,
                })
            } else {
                let target_label = row.label.clone();
                stay(State::ConfirmingWarnings {
                    options,
                    target_profile_id,
                    target_label,
                    timing,
                    warnings,
                })
            }
        }
        (
            State::ConfirmingWarnings {
                target_profile_id,
                timing,
                ..
            },
            Event::ConfirmWarnings { request_id },
        ) => submit(RetrySwitchRequest {
            request_id,
            target_profile_id,
            timing,
        }),
        (
            State::ConfirmingWarnings {
                options,
                target_profile_id,
                timing,
                ..
            },
            Event::CancelConfirmation,
        ) => stay(State::Choosing {
            options,
            selected_profile_id: Some(target_profile_id),
            timing,
        }),
        (State::Submitting { request }, Event::SwitchAnswered { request_id, reply })
            if request.request_id == request_id =>
        {
            match reply {
                AccountReply::OlderRouter => stay(State::OlderRouter),
                AccountReply::Unavailable => stay(State::Unavailable { reason: None }),
                AccountReply::Uncertain => stay(State::Error {
                    message: "Switch result unknown. Retry the same request.",
                    retry_request: Some(request),
                }),
                AccountReply::Answer(answer) => outcome(State::Submitting { request }, answer),
            }
        }
        (
            State::Error {
                retry_request: Some(request),
                ..
            },
            Event::RetryUncertain,
        ) => submit(request),
        (
            State::RollbackPending {
                request_id,
                to_profile_id,
                timing,
                ..
            },
            Event::RetryRollback,
        ) => submit(RetrySwitchRequest {
            request_id,
            target_profile_id: to_profile_id,
            timing: timing.unwrap_or(Timing::AtTurnEnd),
        }),
        (State::Stalled { target_profile_id }, Event::UseCancelAndContinue { request_id }) => {
            submit(RetrySwitchRequest {
                request_id,
                target_profile_id,
                timing: Timing::CancelActiveTurnAndContinue,
            })
        }
        (State::Closed, _) => stay(State::Closed),
        (state, Event::FollowStateChanged(payload)) => {
            match (payload.switch_state, payload.terminal_outcome) {
                (View::Idle, Some(reply)) => outcome(state, reply),
                (view, _) => progress(state, view),
            }
        }
        (state, _) => stay(state),
    }
}

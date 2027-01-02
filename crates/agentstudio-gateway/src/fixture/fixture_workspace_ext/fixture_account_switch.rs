//! Scripted account scenarios use the same saved events as a live session.
use super::{ClientScenario, FixtureWorkspaceExt, SessionRef, SessionSourceError};
use agentstudio_gateway_contract::{
    observation_records::TranscriptEvent,
    session_commands_ext_wire::{
        AccountEligibility as Eligibility, AccountStateChangedPayload, AccountSwitchPhase as Phase,
        AccountSwitchRefusalCode as Code, AccountSwitchTiming as Timing,
        AccountSwitchWarning as Warning, SessionAccountOption, SessionAccountOptions,
        SessionAccountQuotaSummary, SessionAccountRoutingMode,
        SessionAccountSwitchOutcome as Outcome, SessionAccountSwitchState as View,
    },
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Accounts {
    current: Option<String>,
    pending: Option<View>,
    receipts: BTreeMap<String, (String, Timing, Outcome)>,
}
fn label(id: &str) -> String {
    format!("Demo {id}")
}
fn pending(id: String, from: String, timing: Timing) -> View {
    View::RollbackPending {
        switch_id: id.clone(),
        request_id: id,
        from_profile_id: from,
        to_profile_id: "restore".into(),
        timing,
        reason: "Restore interrupted".into(),
    }
}
impl FixtureWorkspaceExt {
    pub(super) fn fixture_options(
        &self,
        target: &SessionRef,
    ) -> Result<Option<SessionAccountOptions>, SessionSourceError> {
        let scenario = self.source.client_scenario;
        if !matches!(
            scenario,
            ClientScenario::AccountSwitch
                | ClientScenario::AccountStalled
                | ClientScenario::AccountRollback
        ) {
            return Ok(None);
        }
        self.source.session_named(target)?;
        let mut sessions = self
            .accounts
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let state = sessions
            .entry(target.session_id.clone())
            .or_insert_with(|| Accounts {
                pending: (scenario == ClientScenario::AccountRollback).then(|| {
                    pending(
                        "01938a3e-7c2d-7a11-8b22-334455667743".into(),
                        "blue".into(),
                        Timing::AtTurnEnd,
                    )
                }),
                ..Default::default()
            });
        let current = state.current.clone().unwrap_or_else(|| "blue".into());
        let reset_at_ms = i64::try_from(self.clock.now_unix_ms().saturating_add(3600000)).ok();
        let accounts = [
            "blue", "green", "floor", "empty", "cooldown", "stale", "disabled", "sign-in",
            "progress", "locked", "restore", "rollback", "refused", "unknown",
        ]
        .into_iter()
        .map(|id| {
            let eligibility = match id {
                "floor" => Eligibility::FloorProtected,
                "empty" => Eligibility::Exhausted { reset_at_ms },
                "cooldown" => Eligibility::Cooldown {
                    until_ms: reset_at_ms,
                },
                "disabled" => Eligibility::Disabled,
                "sign-in" => Eligibility::AuthRequired,
                _ => Eligibility::Eligible,
            };
            SessionAccountOption {
                profile_id: id.into(),
                label: label(id),
                is_current: id == current,
                eligibility,
                quota_summary: (id != "unknown").then_some(SessionAccountQuotaSummary {
                    remaining_basis_points: Some(match id {
                        "floor" => 500,
                        "empty" => 0,
                        _ => 7250,
                    }),
                    floor_basis_points: Some(1000),
                    window_label: Some("weekly".into()),
                    reset_at_ms,
                    observed_at_ms: None,
                    stale: id == "stale",
                    model_family: None,
                }),
            }
        })
        .collect();
        Ok(Some(SessionAccountOptions {
            routing_mode: SessionAccountRoutingMode::AntigravityIsolated,
            current_label: Some(label(&current)),
            current_profile_id: Some(current),
            turn_active: true,
            turn_stalled_on_quota: scenario == ClientScenario::AccountStalled,
            switch_state: state.pending.clone().unwrap_or(View::Idle),
            accounts,
            can_switch_in_place: true,
            requires_single_chat_move: true,
            supported_timings: vec![Timing::AtTurnEnd, Timing::CancelActiveTurnAndContinue],
            unavailable_reason: None,
        }))
    }
    pub(super) fn fixture_switch(
        &self,
        target: &SessionRef,
        request_id: String,
        profile: Option<String>,
        timing: Timing,
    ) -> Result<Value, SessionSourceError> {
        let Some(options) = self.fixture_options(target)? else {
            return Ok(json!({"kind":"olderRouter"}));
        };
        let source = self.source.session_named(target)?;
        let row = options
            .accounts
            .into_iter()
            .find(|r| Some(&r.profile_id) == profile.as_ref())
            .ok_or(SessionSourceError::Denied)?;
        let id = row.profile_id;
        let mut sessions = self
            .accounts
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let state = sessions
            .get_mut(&target.session_id)
            .ok_or(SessionSourceError::Unavailable)?;
        if let Some((to, when, answer)) = state.receipts.get(&request_id) {
            return Ok(if to == &id && *when == timing {
                json!(answer)
            } else {
                json!(Outcome::Refused {
                    code: Code::RequestIdConflict
                })
            });
        }
        let switch_id = request_id.clone();
        let original = options
            .current_profile_id
            .ok_or(SessionSourceError::Unavailable)?;
        let emit = |current: &str, switch_state: View, terminal_outcome: Option<Outcome>| {
            source.append_event(
                1,
                TranscriptEvent::AccountStateChanged {
                    payload: Box::new(AccountStateChangedPayload {
                        current_profile_id: Some(current.into()),
                        current_label: matches!(&terminal_outcome, Some(Outcome::Switched { .. }))
                            .then(|| label(current)),
                        switch_state,
                        terminal_outcome,
                    }),
                },
            )
        };
        let warnings = match row.eligibility {
            Eligibility::Disabled | Eligibility::AuthRequired => {
                return Ok(json!(Outcome::Refused {
                    code: Code::ProfileNotEligible
                }));
            }
            Eligibility::FloorProtected => vec![Warning::BelowWeeklyFloor {
                remaining_basis_points: Some(500),
                floor_basis_points: 1000,
            }],
            Eligibility::Exhausted { reset_at_ms } => vec![Warning::QuotaExhausted { reset_at_ms }],
            Eligibility::Cooldown { until_ms } => vec![Warning::AccountInCooldown { until_ms }],
            Eligibility::Eligible if matches!(id.as_str(), "stale" | "unknown") => {
                vec![Warning::QuotaReadingStale]
            }
            Eligibility::Eligible => vec![],
        };
        let answer = if let Some(View::RollbackPending {
            request_id: prior,
            timing: original_timing,
            ..
        }) = &state.pending
        {
            if prior != &request_id || id != "restore" {
                return Ok(json!(Outcome::Refused {
                    code: Code::RollbackPending
                }));
            }
            if timing != *original_timing {
                return Ok(json!(Outcome::Refused {
                    code: Code::RequestIdConflict
                }));
            }
            state.pending = None;
            Outcome::RolledBack {
                switch_id,
                restored_profile_id: original.clone(),
                reason: "Restored".into(),
            }
        } else if row.is_current {
            Outcome::Refused {
                code: Code::AlreadyOnProfile,
            }
        } else if options.turn_stalled_on_quota && timing == Timing::AtTurnEnd {
            Outcome::Refused {
                code: Code::TurnStalledUseCancelAndContinue,
            }
        } else {
            match id.as_str() {
                "locked" => Outcome::WaitingForLock {
                    switch_id,
                    reason: "Busy".into(),
                },
                "rollback" => Outcome::RolledBack {
                    switch_id,
                    restored_profile_id: original.clone(),
                    reason: "Restored".into(),
                },
                "restore" => {
                    let view = pending(request_id, original.clone(), timing);
                    state.pending = Some(view.clone());
                    emit(&original, view, None)?;
                    return Ok(json!(Outcome::RollbackPending {
                        switch_id,
                        reason: "Restore interrupted".into()
                    }));
                }
                "refused" => Outcome::Refused {
                    code: Code::TargetCollision,
                },
                _ => {
                    if id == "progress" {
                        for phase in [
                            Phase::QuiescingSource,
                            Phase::BackingUp,
                            Phase::Moving,
                            Phase::OpeningTarget,
                        ] {
                            emit(
                                &original,
                                View::Switching {
                                    switch_id: switch_id.clone(),
                                    target_profile_id: id.clone(),
                                    phase,
                                },
                                None,
                            )?;
                        }
                    }
                    state.current = Some(id.clone());
                    Outcome::Switched {
                        switch_id,
                        from_profile_id: Some(original.clone()),
                        to_profile_id: id.clone(),
                        to_label: row.label,
                        warnings,
                    }
                }
            }
        };
        state
            .receipts
            .insert(request_id.clone(), (id.clone(), timing, answer.clone()));
        emit(
            state.current.as_deref().unwrap_or(&original),
            View::Idle,
            Some(answer.clone()),
        )?;
        if id == "progress" && matches!(answer, Outcome::Switched { .. }) {
            return Ok(json!(Outcome::Accepted {
                switch_id: request_id,
                phase: Phase::QuiescingSource,
                warnings: vec![]
            }));
        }
        Ok(json!(answer))
    }
}

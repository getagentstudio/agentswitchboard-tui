use super::*;
use agentstudio_gateway_contract::session_commands_ext_wire::SessionAccountQuotaSummary;

#[test]
fn account_is_hidden_on_legacy_sessions_and_reachable_during_rollback() {
    assert_eq!(
        crate::command_access::capability(COMMAND),
        Some(agstui_opencode_transport::Capability::SessionCommands)
    );
    assert!(!offered(false, &View::Idle));
    assert!(offered(true, &View::Idle));
    assert!(offered(
        false,
        &View::RollbackPending {
            switch_id: "switch".into(),
            request_id: "request".into(),
            from_profile_id: "blue".into(),
            to_profile_id: "green".into(),
            timing: Timing::CancelActiveTurnAndContinue,
            reason: "busy".into()
        }
    ));
}

#[test]
fn account_rows_show_relative_quota_and_keep_manual_overrides_selectable() {
    for (eligibility, disabled, badge) in [
        (Eligibility::FloorProtected, false, "Below floor"),
        (
            Eligibility::Exhausted { reset_at_ms: None },
            false,
            "Exhausted",
        ),
        (
            Eligibility::Cooldown { until_ms: None },
            false,
            "Cooling down",
        ),
        (Eligibility::AuthRequired, true, "Sign in required"),
        (Eligibility::Disabled, true, "Disabled"),
        (Eligibility::Eligible, false, "Eligible"),
    ] {
        let mut row = SessionAccountOption {
            label: "Demo".into(),
            profile_id: "demo".into(),
            is_current: false,
            eligibility,
            quota_summary: Some(SessionAccountQuotaSummary {
                remaining_basis_points: Some(7250),
                floor_basis_points: Some(1500),
                reset_at_ms: Some(180000),
                observed_at_ms: None,
                stale: true,
                window_label: None,
                model_family: None,
            }),
        };
        let entry = account_row(&row, 60000);
        assert_eq!(entry.disabled, disabled);
        assert_eq!(entry.description.unwrap(), format!("{badge} · stale"));
        assert_eq!(entry.details, ["███░░ 72% · floor 15% · resets in 2m"]);
        row.is_current = true;
        let current = account_row(&row, 180000);
        assert!(current.disabled && current.current);
        assert!(current.description.unwrap().starts_with("Current"));
    }
}
#[test]
fn account_labels_do_not_render_private_details() {
    for label in [
        "name@example.invalid",
        "/tmp/private",
        "sk-test",
        "line\nbreak",
        "ya29.example",
    ] {
        assert_eq!(safe_label(label), "Account");
    }
    assert_eq!(safe_label("Demo green"), "Demo green");
}

#[test]
fn account_repair_reset_units() {
    for (minutes, expected) in [
        (0, "reset due"),
        (45, "resets in 45m"),
        (120, "resets in 2h"),
        (195, "resets in 3h 15m"),
        (8640, "resets in 6d"),
        (7980, "resets in 5d 13h"),
    ] {
        let row = SessionAccountOption {
            profile_id: "green".into(),
            label: "Demo".into(),
            is_current: false,
            eligibility: Eligibility::Eligible,
            quota_summary: Some(SessionAccountQuotaSummary {
                remaining_basis_points: None,
                floor_basis_points: None,
                reset_at_ms: Some(1234 + minutes * 60000),
                observed_at_ms: None,
                stale: false,
                window_label: None,
                model_family: None,
            }),
        };
        let entry = account_row(&row, 1234);
        assert_eq!(entry.description.as_deref(), Some("Eligible"));
        assert_eq!(entry.details, [expected]);
    }
}
#[test]
fn account_fixture_rows_fit_the_narrow_dialog() {
    for (id, eligibility, badge, points, detail) in [
        (
            "blue",
            Eligibility::Eligible,
            "Current",
            Some(7250),
            "███░░ 72% · floor 10% · resets in 1h",
        ),
        (
            "green",
            Eligibility::Eligible,
            "Eligible",
            Some(10000),
            "█████ 100% · floor 10% · resets 5d 13h",
        ),
        (
            "floor",
            Eligibility::FloorProtected,
            "Below floor",
            Some(500),
            "░░░░░ 5% · floor 10% · resets in 1h",
        ),
        (
            "empty",
            Eligibility::Exhausted { reset_at_ms: None },
            "Exhausted",
            Some(0),
            "░░░░░ 0% · floor 10% · resets in 1h",
        ),
        (
            "cooldown",
            Eligibility::Cooldown { until_ms: None },
            "Cooling down",
            Some(7250),
            "███░░ 72% · floor 10% · resets in 1h",
        ),
        (
            "disabled",
            Eligibility::Disabled,
            "Disabled",
            Some(7250),
            "███░░ 72% · floor 10% · resets in 1h",
        ),
        (
            "sign-in",
            Eligibility::AuthRequired,
            "Sign in required",
            Some(7250),
            "███░░ 72% · floor 10% · resets in 1h",
        ),
        (
            "stale",
            Eligibility::Eligible,
            "Eligible · stale",
            Some(7250),
            "███░░ 72% · floor 10% · resets in 1h",
        ),
        (
            "unknown",
            Eligibility::Eligible,
            "Eligible · Quota unknown",
            None,
            "",
        ),
    ] {
        let mut row = SessionAccountOption {
            label: format!("Demo {id}"),
            profile_id: id.into(),
            is_current: id == "blue",
            eligibility,
            quota_summary: points.map(|remaining| SessionAccountQuotaSummary {
                remaining_basis_points: Some(remaining),
                floor_basis_points: Some(1000),
                reset_at_ms: Some(if id == "green" { 7980 * 60000 } else { 3600000 }),
                observed_at_ms: None,
                stale: id == "stale",
                window_label: None,
                model_family: None,
            }),
        };
        let entry = account_row(&row, 0);
        assert_eq!(entry.title, row.label);
        assert_eq!(entry.description.as_deref(), Some(badge), "{id}");
        assert!(format!("{} {badge}", entry.title).chars().count() <= 38);
        if detail.is_empty() {
            assert!(entry.details.is_empty());
        } else {
            assert_eq!(entry.details, [detail], "{id}");
            assert!(entry.details[0].chars().count() <= 38, "{id}");
            if id == "green" {
                row.quota_summary.as_mut().unwrap().floor_basis_points = Some(10000);
                let full = account_row(&row, 0);
                assert_eq!(full.details, ["█████ 100% floor 100% resets 5d 13h"]);
                assert!(full.details[0].chars().count() <= 38);
            }
        }
    }
}

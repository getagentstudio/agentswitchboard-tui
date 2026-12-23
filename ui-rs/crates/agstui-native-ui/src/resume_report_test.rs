use super::resume_command;
use opencode_tui::Route;

const SESSION_V7: &str = "01a2a0dd-1234-7000-8000-1111aaaa2222";
const SESSION_V4: &str = "01a2a0dd-1234-4000-8000-1111aaaa2222";
const MACHINE: &str = "01a2a0dd-0000-7000-8000-00000000cafe";
const WORKSPACE: &str = "01a2a0dd-0000-7000-8000-00000000beef";

fn session(id: &str) -> Route {
    Route::Session { id: id.into() }
}

fn command(route: &Route, workspace: Option<&str>, machine: Option<&str>) -> Option<Vec<String>> {
    resume_command(route, workspace, |_| machine.map(str::to_owned))
}

#[test]
fn a_session_resumes_on_the_mac_that_holds_it() {
    for id in [SESSION_V7, SESSION_V4] {
        assert_eq!(
            command(&session(id), Some(WORKSPACE), Some(MACHINE)).unwrap(),
            ["agstui", "--machine", MACHINE, "--session", id]
        );
        assert_eq!(
            command(&session(id), None, None).unwrap(),
            ["agstui", "--session", id]
        );
    }
    // A machine ID the launcher would refuse is left out rather than breaking the command.
    for bad in [
        "m",
        "01a2a0dd-0000-4000-8000-00000000cafe",
        &MACHINE.to_uppercase(),
    ] {
        assert_eq!(
            command(&session(SESSION_V7), None, Some(bad)).unwrap(),
            ["agstui", "--session", SESSION_V7]
        );
    }
}

#[test]
fn home_keeps_its_workspace_and_unnamed_routes_keep_the_last_report() {
    assert_eq!(
        command(&Route::Home, Some(WORKSPACE), Some(MACHINE)).unwrap(),
        ["agstui", "--workspace", WORKSPACE]
    );
    assert_eq!(command(&Route::Home, None, None).unwrap(), ["agstui"]);
    // OpenCode's placeholder session and plugin routes name nothing to reopen.
    assert_eq!(command(&session("dummy"), None, Some(MACHINE)), None);
    let plugin = Route::Plugin {
        id: "switchboard".into(),
        name: "sessions".into(),
    };
    assert_eq!(command(&plugin, None, None), None);
    // A session ID the launcher cannot take reports home instead of a failing command.
    for id in ["ses_demo", &SESSION_V7.to_uppercase()] {
        assert_eq!(
            command(&session(id), Some(WORKSPACE), Some(MACHINE)).unwrap(),
            ["agstui", "--workspace", WORKSPACE]
        );
    }
}

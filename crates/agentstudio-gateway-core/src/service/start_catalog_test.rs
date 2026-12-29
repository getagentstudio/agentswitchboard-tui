use super::*;
use serde_json::json;
fn machine(end: u8) -> MachineId {
    format!("01938a3e-7c2d-7a11-8b22-33445566774{end}")
        .parse()
        .unwrap()
}
fn options(program: &str) -> Value {
    json!({"agents":[{"agentProgram":program,"endpoint":{"endpointId":"new","serviceId":"new"},"models":[],"modes":[],"catalogue":"none"}],"folders":["/new"],"foldersTruncated":false})
}
#[test]
fn only_the_same_mac_and_agent_can_fill_missing_choices() {
    let cache = StartCatalog::default();
    let mut full = options("claude");
    full["agents"][0]["models"] = json!([{"id":"h","name":"Haiku","efforts":["high"]}]);
    full["agents"][0]["modes"] = json!([{"id":"code","name":"Code"}]);
    full["agents"][0]["endpoint"]["endpointId"] = json!("old");
    full["folders"] = json!(["/old"]);
    cache.fill(machine(1), full.clone());
    for (mac, program) in [(2, "claude"), (1, "cursor")] {
        assert_eq!(cache.fill(machine(mac), options(program)), options(program));
    }
    let mut latest = options("claude");
    latest["agents"][0]["modes"] = json!([{"id":"plan","name":"Plan"}]);
    let filled = cache.fill(machine(1), latest.clone());
    assert_eq!(filled["agents"][0]["modes"], latest["agents"][0]["modes"]);
    assert_eq!(filled["agents"][0]["models"], full["agents"][0]["models"]);
    assert_eq!(filled["agents"][0]["catalogue"], "lastSeen");
    assert_eq!(filled["folders"], latest["folders"]);
    assert_eq!(
        filled["agents"][0]["endpoint"],
        latest["agents"][0]["endpoint"]
    );
    assert!(serde_json::from_value::<StartOptions>(filled).is_ok());
    let refused = json!({"kind":"refused"});
    assert_eq!(cache.fill(machine(1), refused.clone()), refused);
    assert_eq!(
        cache.fill(machine(1), options("claude"))["agents"][0]["modes"],
        full["agents"][0]["modes"]
    );
}

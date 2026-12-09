//! V8 as two independently launched, signed OS processes: `link-daemon-peer`
//! and `link-gateway-peer` on stock tokio-quiche with BBR v2. The workspace
//! runner signs every executable at the top of the profile directory
//! (TeamIdentifier=974QD84WVC) before this test runs, which covers the files
//! `CARGO_BIN_EXE_*` names.

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout, Command, Stdio};

use agentstudio_link_wire::wire_limits::{
    DAEMON_TRACKED_MEMORY_BYTES, GATEWAY_TRACKED_MEMORY_BYTES,
};

use crate::socket_harness::native_rss_bytes;

fn spawn(program: &str, arguments: &[&str]) -> (Child, BufReader<ChildStdout>) {
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (child, stdout)
}

/// Reads lines until one starts with `key`, returning the rest of it.
fn read_until(reader: &mut BufReader<ChildStdout>, key: &str, seen: &mut Vec<String>) -> String {
    loop {
        let mut line = String::new();
        assert!(
            reader.read_line(&mut line).unwrap() > 0,
            "peer ended before {key}: {seen:?}"
        );
        let line = line.trim_end().to_owned();
        seen.push(line.clone());
        if let Some(rest) = line.strip_prefix(key) {
            return rest.trim().to_owned();
        }
    }
}

#[test]
fn v8_two_signed_peer_processes_carry_a_384_kib_item_and_forty_requests_on_bbr_v2() {
    let identity = tempfile::tempdir().unwrap();
    let (mut daemon, mut daemon_out) = spawn(
        env!("CARGO_BIN_EXE_link-daemon-peer"),
        &[
            "--bind",
            "127.0.0.1:0",
            "--profile",
            "narrow",
            "--identity-dir",
            identity.path().to_str().unwrap(),
        ],
    );
    let mut daemon_lines = Vec::new();
    let address = read_until(&mut daemon_out, "LISTENING", &mut daemon_lines);
    let daemon_receipt = read_until(&mut daemon_out, "RECEIPT", &mut daemon_lines);

    let (mut gateway, mut gateway_out) = spawn(
        env!("CARGO_BIN_EXE_link-gateway-peer"),
        &["--daemon", &address, "--profile", "narrow"],
    );
    let mut gateway_lines = Vec::new();
    let gateway_receipt = read_until(&mut gateway_out, "RECEIPT", &mut gateway_lines);
    let item_equal = read_until(&mut gateway_out, "ITEM_EQUAL", &mut gateway_lines);
    let served = read_until(&mut gateway_out, "SERVED", &mut gateway_lines);
    let gateway_tracked: usize = read_until(&mut gateway_out, "TRACKED_PEAK", &mut gateway_lines)
        .parse()
        .unwrap();
    read_until(&mut gateway_out, "DONE", &mut gateway_lines);

    // Native memory, read from outside each process while both still run.
    let gateway_rss = native_rss_bytes(gateway.id());
    let daemon_rss = native_rss_bytes(daemon.id());

    drop(gateway.stdin.take());
    assert!(gateway.wait().unwrap().success());
    drop(daemon.stdin.take());
    let daemon_tracked: usize = read_until(&mut daemon_out, "TRACKED_PEAK", &mut daemon_lines)
        .parse()
        .unwrap();
    assert!(daemon.wait().unwrap().success());

    println!("daemon receipt:  {daemon_receipt}");
    println!("gateway receipt: {gateway_receipt}");
    println!(
        "tracked link memory: gateway {gateway_tracked} B, daemon {daemon_tracked} B; \
         native RSS: gateway {gateway_rss:?} B, daemon {daemon_rss:?} B"
    );
    assert_eq!(
        daemon_receipt, gateway_receipt,
        "both ends record the same settings"
    );
    assert!(gateway_receipt.contains("cc=bbr2_gcongestion"));
    assert_eq!(
        item_equal, "true",
        "the 384 KiB item is byte for byte equal"
    );
    assert_eq!(served, "40", "forty requests on one connection");
    assert!(gateway_tracked <= GATEWAY_TRACKED_MEMORY_BYTES);
    assert!(daemon_tracked <= DAEMON_TRACKED_MEMORY_BYTES);
}

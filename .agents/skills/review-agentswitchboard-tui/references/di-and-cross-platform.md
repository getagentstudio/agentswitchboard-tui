# Gateway portability and signing checks

For each changed boundary, name the consumer, the dependency path, the platform that supplies the capability and the test that would expose a wrong binding. Distinguish existing debt from a new dependency. Report missing platform evidence separately.

## 1. Portable dependency graph (D175)

- Trace normal and build dependencies, including unified features, from the real client. Keep `agentstudio-gateway-contract`, `agentstudio-link-wire`, `agentstudio-link-core` and any future `agentstudio-gateway-core` free of I/O. Reject desktop edges to `unix_http`, `local-peer-auth`, `agentstudio-router-broker`, `agstui-launcher`, `rustix`, `libc` or `tokio/signal`. A `cfg(unix)` or `cfg(target_os = "macos")` fork in core logic still puts the platform decision in the wrong place.
- Inspect upstream `central-link-protocol`, `fleet-identity-protocol`, `fleet-rpc` and `workspace-model` closures. Keep UUID parsing separate from `uuid` features `rng` and `v7` and calls to `Uuid::now_v7()`. Trace default `chrono` clock features into `iana-time-zone`, and automation or board imports into `agent-automation`, `jiff-tzdb`, `croner`, `petgraph` or `message-board`. Require the smallest data contract for the consumer.
- Inspect `.cargo/config.toml` and `CMAKE_TOOLCHAIN_FILE` when changing quiche or BoringSSL. Check the final link for symbol collisions between `boring-sys` and `aws-lc-sys`.
- Require target-specific compile and link evidence for `aarch64-apple-ios`, Linux (`x86_64-unknown-linux-gnu`) and macOS. For runtime claims, observe in-process OpenCode start, request and cancellation on iOS without a socket, and desktop connection, refusal and shutdown on each affected host. A cross-build leaves runtime open.

## 2. Runtime ports

- Follow the key handle from the platform's identity store to signing. Require an injected store and signer (for example, `IdentityKeyStore` and `Signer`). In `ml_dsa_identity.rs` and `tls_identity_files.rs`, confine PEM helpers to fixtures or test support. Reject production `std::fs` key I/O even at mode `0600`. Require `Zeroizing` buffers for seeds, tickets and bearers. Refuse staged file and inline bearers in default broker mode.
- Inspect configuration serialization and debug output with a synthetic person bearer. Require a non-serializable, wipeable credential buffer and verify the serialized file contains no bearer. For recovery after a 1011 close, trace the real credential provider to a fresh mint. A fixture reload or operator SIGHUP in `remote_link_launch.rs` alone cannot establish automatic recovery.
- Separate public-root Central TLS in `central_tls.rs` from introduced daemon raw-key pins in `tls_pin_hook.rs` and `quiche_app.rs`. Refuse a valid public chain with the wrong daemon key. Inject UDP, trust and identity. Reject library-wide rustls provider installation (`install_default`). Preserve loopback restrictions for the local broker. Route non-loopback discovery through a separately authenticated remote port.
- Advance one clock through gateway, link and `unix_http/observation_response.rs`. Check `SystemTime::now()`, `tokio::time::Instant::now()`, `tokio::time::interval()` and real time hidden in `ManualClock::default()`. Pass in nonce and ID issuers. Keep SIGHUP, SIGTERM and config reads such as `std::fs::read_to_string` at the host.
- Trace `peer_auth.rs` through the desktop ports. Require platform evidence for macOS (`MacOsPeerAuthenticator`, SecCode and LOCAL_PEERTOKEN) and Linux (DEL-06). Check that the launcher verifies the child before resuming it, keeps `POSIX_SPAWN_START_SUSPENDED` on macOS and preserves `CLOEXEC`, `O_NOFOLLOW`, socket-parent owner and `0700` checks. Split responsibilities if `thin_launcher_policy.rs` limits size. Reject a removed guard.

## 3. Any-terminal client

- Exercise local, SSH and multiplexer sessions. Compare the child's environment with the launch policy. Preserve `TERM`, `COLORTERM`, `LANG`, `LC_*` and needed `TMUX`, `SSH_TTY`, `KITTY_WINDOW_ID`, `TERMINFO`, `TERMINFO_DIRS` and `XDG_RUNTIME_DIR`. Keep `BUN_OPTIONS`, `NODE_OPTIONS`, `DYLD_*`, `LD_*`, proxy and TLS overrides out.
- In the native Rust TUI (`ui-rs/`, `agstui-driving-core`, `agstui-projection`, `agstui-opencode-transport`), check that portable core logic takes an injected `LinkClock`, `GatewayBackend`, and render-boundary `SanitizedText` with zero direct system-clock reads, zero `vendors/opencode` edits, zero direct `ring` dependencies, and zero JS/Bun runtime (`opencode-tui`/`opencode-plugin` `ts`/`script` features remain off). Check error text and terminal rendering on macOS and Linux. Keep `vendors/opencode` read-only.

## 4. Post-quantum cryptography (D130)

Trace each changed signature, manifest, key, TLS handshake, ticket, JWT or digest to its verifier. Inspect new imports and feature edges for `ED25519`, `Ed25519KeyPair`, `ed25519`, `ECDSA_P256`, `ECDSA_P384`, RSA, `ring::`, `aws-lc-fips-sys` and `SHA256`. Reject new internal uses. The Ed25519 and SHA-256 in `cdhash_manifest.rs` and `sign_cdhash_manifest.rs` are debt pending replacement. The OS exception covers only the SHA-256 CDHash format SecCode supplies. It grants no exception for manifest keys, signatures or messages.

Compare signing with `peer_pop.rs`. Require `ML_DSA_65`, 32-byte FIPS 204 seeds, explicit `alg` and `kid`, hybrid TLS 1.3 `X25519MLKEM768`, AES-256-GCM and SHA-512, HKDF-SHA512 or HMAC-SHA512 for their respective roles. Verify the pin at read admission and again at reply release by expiring it between the two. Trace the send state machine to show no ticket can enter 0-RTT early data.

## 5. Refusal and fixture evidence

Check the executed refusal cases in both staged and ordinary builds, including release without defaults. Require `clippy --all-targets -- -D warnings` under each supported feature combination changed. Trace every `router_broker` fixture to an isolated `router_root`. Reject fallback to the user's normal or debug broker. Apply [campaign depth and guard evidence](verification-and-hygiene.md) to check eviction reachability, independent results and each restored refusal.

# Switchboard TUI third-party notices

## OpenCode

Copyright (c) 2025 opencode. Distributed under the
[MIT License](https://github.com/anomalyco/opencode/blob/224ee6e2b793f63aec5e52a31f3a96ae7349a738/LICENSE).

The `vendors/opencode` submodule declared in `.gitmodules` points to
[anomalyco/opencode at 224ee6e2b793f63aec5e52a31f3a96ae7349a738](https://github.com/anomalyco/opencode/tree/224ee6e2b793f63aec5e52a31f3a96ae7349a738).
The native Rust UI workspace in `ui-rs/Cargo.toml` uses the unmodified
upstream Rust crates in `vendors/opencode`.

For release binaries, `scripts/tooling/generate-release-notices.ts` generates
third-party notices, including those for the native OpenTUI library built by
`scripts/tooling/build-opentui-novideo.ts`.
The release checks in `scripts/tooling/verify-release-licenses.ts` verify
those notices.

## Verification harness dependencies

The verification harness uses three packages declared in `package.json`.

- **@wterm/core** (Apache License 2.0, [vercel-labs/wterm](https://github.com/vercel-labs/wterm))
  supplies the headless terminal emulator core. The harness uses its cell,
  cursor, row and theme types in `scripts/verification/tui/wterm-terminal-core.ts`.
- **@wterm/dom** (Apache License 2.0, [vercel-labs/wterm](https://github.com/vercel-labs/wterm))
  supplies the DOM terminal renderer used in `scripts/verification/tui/wterm-original-capture.ts`.
- **@wterm/ghostty** (Apache License 2.0, [vercel-labs/wterm](https://github.com/vercel-labs/wterm))
  supplies the libghostty-powered WebAssembly core that performs VT emulation
  in `scripts/verification/tui/wterm-terminal-core.ts`.

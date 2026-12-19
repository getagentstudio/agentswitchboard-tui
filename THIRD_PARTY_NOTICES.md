# Switchboard TUI third-party notices

## OpenCode

Copyright (c) 2025 opencode. Distributed under the
[MIT License](https://github.com/anomalyco/opencode/blob/521ceac004e59fbbfca0929596107cd8430f2b26/LICENSE).

The `vendors/opencode` submodule declared in `.gitmodules` points to
[anomalyco/opencode at 521ceac004e59fbbfca0929596107cd8430f2b26](https://github.com/anomalyco/opencode/tree/521ceac004e59fbbfca0929596107cd8430f2b26).
The root `package.json` maps #opencode-tui, #opencode-client and
#opencode-global to the upstream terminal UI, client and global utilities.

## Direct imports from OpenCode dependencies

Switchboard TUI also uses packages installed with the submodule. Preserve the
license and copyright notices supplied with each package.

- **@opentui/solid** supplies the JSX runtime for
  `apps/agentswitchboard-tui/src/plugins/switchboard-stage1/tui.tsx` and
  the build transform used in `apps/agentswitchboard-tui/build.ts` and
  `apps/agentswitchboard-tui/src/plugins/plugin-materializer.test.ts`.
- **@opentui/keymap** supplies the test keymap and add-ons used in
  `apps/agentswitchboard-tui/src/plugins/interrupt-key-layer.test.ts`.
- **effect** provides the runtime used in
  `packages/agentstudio-gateway-client/src/effect-runtime.ts` and
  `apps/agentswitchboard-tui/src/opencode/render-attachment.ts`.
- **@effect/platform-node** supplies the Node file system layer in
  `apps/agentswitchboard-tui/src/opencode/render-attachment.ts`.

# Releasing the terminal app

Installing `agstui`, `agstui-ui`, `agentstudio-gateway` or `agentstudio-daemon` for the owner's daily use is a release, also when nothing else deploys. When every step so far has passed, go on to the next without asking the owner. The standing orders, when to stop and the order across repositories are in the [Router's RELEASE.md](https://github.com/agentswitchboard/agent-collaboration/blob/main/RELEASE.md#0-authorization--safety-boundaries). Local builds and tests alone never replace the installed programs.

## 1. Prove the commit

1. Pick one commit on `main` with green checks, the Verifier's receipt, a clean independent review and the Lead's acceptance.
2. Record the exact features and build flags of the release programs. They hold `staged=none` and no test, debug or fixture feature ([how](.agents/skills/verify-agentswitchboard-tui/references/staging-wss-cutover.md#identify-the-release-binaries)).
3. Prove all six grids, with live session rows in the picker, through `@wterm` `0.6.1` or a direct PTY and without `tmux` ([native journeys](.agents/skills/verify-agentswitchboard-tui/references/native-wterm-journeys.md)).
4. Run the [hosted staging journey](.agents/skills/verify-agentswitchboard-tui/references/staging-wss-cutover.md). While it is `draft`, the smoke in section 4 stands in for it; write down what staging leaves unverified.

## 2. Build and sign

Push the tag `v<version>` on that commit, then start `.github/workflows/release.yml` (pushing the tag alone starts nothing): `gh workflow run release.yml --ref main -f tag=v<version>`. It builds, signs and checks the four programs and keeps them as a workflow artifact. It publishes and installs nothing.

```sh
gh run download <run-id> -n agentswitchboard-tui-aarch64-apple-darwin -D <new-dir>
tar -xzf <new-dir>/release.tar.gz -C <new-dir>
(cd <new-dir> && shasum -a 512 -c SHA512SUMS)
```

## 3. Install, one Mac at a time

Take each enrolled Mac where `agstui` is installed, secondary Macs first.

1. Save a dated backup of the files that the links in `~/.local/bin/` lead to, not only the links.
2. Put the four programs in a fresh folder for this version and switch the links in one step. Never write over an existing version's folder.
3. Run the smoke in section 4 before the next Mac.

## 4. Read-only smoke

Use the owner's running production Router and signed-in identity. On each Mac, whoever installed shows:

- the login works: `agstui` connects with that identity and asks for no new login;
- the programs that answer are the ones just installed: each running process runs from this version's folder. A link or `--version` doesn't prove it, because an older process can keep answering after the switch;
- traffic in both directions (`rxbytes > 0` and `txbytes > 0`);
- the `gateway.sock` bind at `0600`;
- the session list and one opened session in `agstui`;
- a clean end, with no process left over.

Start no session. Write no approval or admission. Leave keys, the Keychain and the running Router alone. Confirm from observed operations that zero mutations occurred; if the route cannot demonstrate zero mutation, stop before running it. A step that would write to production goes to the owner first.

## 5. If it fails

Put the saved programs and links back at once and stop the release. Repair through a normal reviewed pull request and start again at section 1.

## 6. Receipt

Record the commit, the tag, the checksums, each Mac's result and backup, and every gap, under the Router's [§3.7](https://github.com/agentswitchboard/agent-collaboration/blob/main/RELEASE.md#37-cutover-unverified-boundary-reconciliation).

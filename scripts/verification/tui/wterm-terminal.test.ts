import { expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { TerminalHarness, until } from "./fixture-terminal.ts";
import { NativeScreen } from "./native-journey-rig.ts";
import { encodeBracketedPaste, encodeTerminalKeys } from "./wterm-key-encoder.ts";
import { renderOriginal, resolveOriginalInitialDimensions } from "./wterm-original-capture.ts";
import { ManagedPty } from "./wterm-pty-session.ts";
import {
  ADOPTED_TUI_GRIDS,
  createTerminalCore,
  gridText,
  parseGridDimensions,
  qualifyWtermEngine,
  replayTerminal,
  selectedPickerRow,
  snapshotGrid,
} from "./wterm-terminal-core.ts";

test("pinned Ghostty engine answers theme queries, switches screens and reflows", async () => {
  const result = await qualifyWtermEngine();
  expect(result.versions).toEqual({
    "@wterm/core": "0.6.1",
    "@wterm/dom": "0.6.1",
    "@wterm/ghostty": "0.6.1",
  });
  expect(result.wasmSha512).toMatch(/^[a-f0-9]{128}$/);
  expect(result.darkResponse).toBe("\x1b[?997;1n");
  expect(result.lightResponse).toBe("\x1b[?997;2n");
  expect(result.reflow).toEqual(["1234567890ab", "cdefghij    "]);
  expect(result.altScreen).toEqual([true, false]);
});

test("all six grids preserve leading insets, blank lines and wide glyphs", async () => {
  expect(ADOPTED_TUI_GRIDS).toEqual(["120x36", "76x30", "48x24", "48x12", "40x24", "32x24"]);
  for (const grid of ADOPTED_TUI_GRIDS) {
    const { columns, rows } = parseGridDimensions(grid);
    const core = await createTerminalCore(columns, rows);
    try {
      expect([core.getCols(), core.getRows()].join("x")).toBe(grid);
      core.writeString("  ┃    ⚙ Call tool ▸ Action: 界\r\n\r\n  ┃  Tool: 📂");
      expect(gridText(snapshotGrid(core)).split("\n").slice(0, 3)).toEqual([
        "  ┃    ⚙ Call tool ▸ Action: 界",
        "",
        "  ┃  Tool: 📂",
      ]);
    } finally {
      core.dispose();
    }
  }
});

test("replay refuses unordered, fractional and out-of-range offsets", async () => {
  const core = await createTerminalCore(76, 30);
  try {
    for (const offsets of [[2, 1], [-1], [4], [1.5], [NaN]]) {
      const changes = offsets.map((byteOffset) => ({ byteOffset, columns: 40, rows: 24 }));
      expect(() => replayTerminal(core, Buffer.from("abc"), changes)).toThrow();
    }
  } finally {
    core.dispose();
  }
});

test("selectedPickerRow reads the highlighted two-line Wave 2 picker row without a prefix", async () => {
  const core = await createTerminalCore(76, 12);
  try {
    core.writeString(
      "\x1b[48;2;20;20;20mSessions                                                          esc\r\n" +
        "Search sessions…                                                     \r\n" +
        "All (2)  Waiting  Archived                                           \r\n" +
        "                                                                     \r\n" +
        "Daily fixture                                                      2m\r\n" +
        "Claude · Running                                                     \r\n" +
        "\x1b[48;2;40;60;110mSecondary fixture                                                  5m\r\n" +
        "Claude · Needs approval                                              \x1b[48;2;20;20;20m\r\n",
    );
    expect(selectedPickerRow(snapshotGrid(core))).toEqual({
      title: "Secondary fixture",
      details: "Claude · Needs approval",
    });
    core.writeString("\x1b[2J\x1b[HTranscript body\r\nMessage #20\r\n");
    expect(selectedPickerRow(snapshotGrid(core))).toBeUndefined();
  } finally {
    core.dispose();
  }
});

test("key tokens distinguish control chords, literal text, application cursor and paste modes", () => {
  const text = (keys: readonly string[], cursorKeysApp = false): string =>
    new TextDecoder().decode(encodeTerminalKeys(keys, { cursorKeysApp }));
  expect(text(["-l", "C-c", "-l", "Enter", "界", "/timeline", "7", "v2.0"])).toBe(
    "C-cEnter界/timeline7v2.0",
  );
  expect(() => text(["-l"])).toThrow();
  for (const [index, letter] of Array.from("abcdefghijklmnopqrstuvwxyz").entries()) {
    expect(text(["C-" + letter, "C-" + letter.toUpperCase()])).toBe(
      String.fromCharCode(index + 1).repeat(2),
    );
  }
  expect(text(["Up", "Down", "Right", "Left"])).toBe("\x1b[A\x1b[B\x1b[C\x1b[D");
  expect(text(["Up", "Down", "Right", "Left"], true)).toBe("\x1bOA\x1bOB\x1bOC\x1bOD");
  expect(text(["Enter", "Escape", "Tab", "BTab", "Space", "BSpace", "Home", "End"])).toBe(
    "\r\x1b\t\x1b[Z \x7f\x1b[H\x1b[F",
  );
  expect(text(["PageUp", "PPage", "PageDown", "NPage"])).toBe("\x1b[5~\x1b[5~\x1b[6~\x1b[6~");
  expect(text(Array.from({ length: 12 }, (_, i) => "F" + (i + 1)))).toBe(
    "\x1bOP\x1bOQ\x1bOR\x1bOS\x1b[15~\x1b[17~\x1b[18~\x1b[19~\x1b[20~\x1b[21~\x1b[23~\x1b[24~",
  );
  expect(new TextDecoder().decode(encodeBracketedPaste("界", false))).toBe("界");
  expect(new TextDecoder().decode(encodeBracketedPaste("界", true))).toBe("\x1b[200~界\x1b[201~");
});

test("original capture requires the actual origin before starting a server or browser", async () => {
  const final = { columns: 40, rows: 24 };
  const resizes = [{ byteOffset: 0, ...final }];
  const origin = { initialColumns: 76, initialRows: 30 };
  expect(resolveOriginalInitialDimensions(final)).toEqual(final);
  expect(resolveOriginalInitialDimensions({ ...final, ...origin, resizes })).toEqual({
    columns: 76,
    rows: 30,
  });
  expect(
    resolveOriginalInitialDimensions({ ...final, initialColumns: 40, initialRows: 24 }),
  ).toEqual(final);
  for (const invalid of [
    { resizes },
    { resizes, initialColumns: 76 },
    { resizes, initialRows: 30 },
    origin,
    { initialRows: 24 },
    { initialColumns: 40 },
  ]) {
    expect(() => resolveOriginalInitialDimensions({ ...final, ...invalid })).toThrow();
  }
  for (const invalid of [0, -1, 65536, 1.5, NaN, Infinity]) {
    for (const axis of ["columns", "rows", "initialColumns", "initialRows"]) {
      expect(() =>
        resolveOriginalInitialDimensions({ ...final, ...origin, resizes, [axis]: invalid }),
      ).toThrow();
    }
  }
  await expect(
    renderOriginal({
      ...final,
      resizes,
      chrome: "",
      output: "",
      bytes: new Uint8Array(),
      checkpoint: "probe",
      sourceHead: "",
      binarySha512: "",
    }),
  ).rejects.toThrow(
    "renderOriginal requires explicit initialColumns and initialRows when resizes is non-empty",
  );
});

function openHarness(directory: string): TerminalHarness {
  return new TerminalHarness({ path: "/bin/sh", sha512: "0".repeat(128) }, directory, directory, {
    columns: 76,
    rows: 30,
  });
}

test("only process image verification requires lsof", () => {
  const directory = mkdtempSync(join(tmpdir(), "no-lsof-"));
  const originalPath = process.env.PATH;
  const app = { path: "/bin/sh", sha512: "0".repeat(128) };
  try {
    process.env.PATH = "";
    const harness = new TerminalHarness(app, directory, directory);
    expect(() => harness.verifyImage(process.pid, app)).toThrow("lsof is required");
  } finally {
    if (originalPath === undefined) delete process.env.PATH;
    else process.env.PATH = originalPath;
    rmSync(directory, { recursive: true, force: true });
  }
});

test("direct launches keep the default viewport and pass fixture and relay arguments literally", async () => {
  const directory = mkdtempSync(join(tmpdir(), "launch-"));
  const app = { path: "/bin/echo", sha512: "0".repeat(128) };
  const harness = new TerminalHarness(app, directory, join(directory, "terminal"));
  try {
    const socket = join(directory, "gateway's socket");
    const direct = harness.launch("direct", socket, ["--extra-plugin", "$HOME/file"]);
    const relay = harness.launchRelay("relay", "/bin/echo", socket, directory);
    for (const terminal of [direct, relay]) {
      await harness.ready(terminal);
      await harness.exited(terminal, 0, { requireProfileClosed: false });
      expect(harness.dimensions(terminal)).toEqual({ columns: 130, rows: 40 });
    }
    const decode = (bytes: Uint8Array): string => new TextDecoder().decode(bytes).trimEnd();
    expect(decode(harness.rawBytes(direct))).toBe(
      [
        "--gateway-socket",
        socket,
        "--session",
        "ses_fixture",
        "--trace",
        direct.traceFile,
        "--extra-plugin",
        "$HOME/file",
      ].join(" "),
    );
    expect(decode(harness.rawBytes(relay))).toBe([socket, app.path, directory].join(" "));
  } finally {
    harness.stop();
    rmSync(directory, { recursive: true, force: true });
  }
});

test("ManagedPty delivers SIGWINCH and the new size to the running child", async () => {
  const directory = mkdtempSync(join(tmpdir(), "pty-resize-"));
  const script = `
    function report(event) {
      const result = Bun.spawnSync(["stty", "size"], { stdin: "inherit" });
      if (result.exitCode !== 0) process.exit(1);
      console.log(event + " " + result.stdout.toString().trim());
    }
    process.on("SIGWINCH", () => {
      report("SIGWINCH");
      process.exit(0);
    });
    process.stdin.resume();
    report("READY");
  `;
  const pty = new ManagedPty({
    argv: [process.execPath, "-e", script],
    env: { PATH: "/usr/bin:/bin" },
    initial: parseGridDimensions("120x36"),
    exitFile: join(directory, "child.exit"),
  });
  const output = (): string => Buffer.from(pty.rawBytes()).toString();
  try {
    await pty.corePromise;
    await until("child ready at 120x36", () => output().includes("READY 36 120") ? true : undefined);
    pty.resize(parseGridDimensions("76x30"));
    await until("child SIGWINCH after resize", () => output().includes("SIGWINCH ") ? true : undefined);
    expect(await pty.exitReceipt).toBe(0);
    expect(output()).toContain("SIGWINCH 30 76");
  } finally {
    pty.stop();
    await pty.exitReceipt;
    rmSync(directory, { recursive: true, force: true });
  }
}, 15000);

for (const restore of [true, false]) {
  test(`a late screen observer ${restore ? "accepts restored" : "rejects unrestored"} terminal flags`, async () => {
    const directory = mkdtempSync(join(tmpdir(), "pty-flags-"));
    const script = [
      "set -e",
      "saved=$(stty -g)",
      // Treat Ctrl+C as a line ending. Switching back from raw mode can
      // itself leave the kernel's PENDIN flag set on macOS.
      "stty -echo -isig -opost eol ^C",
      "printf READY",
      "dd bs=1 count=1 >/dev/null 2>&1",
      restore ? 'stty "$saved"' : "exit 0",
    ].join("\n");
    const pty = new ManagedPty({
      argv: ["/bin/sh", "-c", script],
      env: { PATH: "/usr/bin:/bin" },
      initial: { columns: 48, rows: 24 },
      exitFile: join(directory, "relay.exit"),
    });
    try {
      await pty.corePromise;
      // Make the child win the race before constructing any screen observer.
      await until("child changed flags", () => Buffer.from(pty.rawBytes()).includes("READY") ? true : undefined);
      const screen = new NativeScreen(pty, directory, () => {});
      if (restore) await screen.exitCleanly();
      else await expect(screen.exitCleanly()).rejects.toThrow("terminal flags changed");
    } finally {
      pty.stop();
      await pty.exitReceipt;
      rmSync(directory, { recursive: true, force: true });
    }
  });
}

test("real PTY forwards negotiated replies, literal keys, F6, paste, Ctrl-C and kernel resizes", async () => {
  const directory = mkdtempSync(join(tmpdir(), "pty-"));
  const harness = openHarness(directory);
  const script = [
    "stty raw -echo",
    "printf '\\033[?1049h\\033[?2004h\\033[?1h\\033[H\\033[6n'",
    "dd bs=1 count=6 2>/dev/null | od -An -tx1 | tr -d ' \\n'",
    "printf '\\r\\n'",
    "stty size",
    "printf '\\r\\nREADY'",
    "dd bs=1 count=28 2>/dev/null | od -An -tx1 | tr -d ' \\n'",
    "printf '\\r\\nINPUT'",
    "dd bs=1 count=1 >/dev/null 2>&1",
    "printf '\\033[H\\033[999G!\\033[2;1H'; stty size",
    "dd bs=1 count=1 >/dev/null 2>&1",
    // With origin mode and horizontal margins, CHA clamps to the right margin
    // even though the kernel still reports a 40-column terminal.
    "printf '\\033[H\\033[2K\\033[?69h\\033[1;35s\\033[?6h\\033[999G!\\033[2;1HMARGIN '; stty size",
    "dd bs=1 count=1 >/dev/null 2>&1",
  ].join("\n");
  try {
    const pane = harness.launchCommand("input", ["/bin/sh", "-c", script]);
    await harness.ready(pane);
    await harness.visible(pane, "initial", "READY", "30 76", "1b5b313b3152");
    expect(harness.initialDimensions(pane)).toEqual({ columns: 76, rows: 30 });
    expect(harness.usingAltScreen(pane)).toBe(true);
    harness.sendKeys(pane, "-l", "C-c", "Enter", "F6", "Up");
    harness.paste(pane, "abc");
    harness.sendKeys(pane, "C-c");
    await harness.visible(
      pane,
      "input",
      "INPUT",
      "432d630d1b5b31377e1b4f411b5b3230307e6162631b5b3230317e03",
    );
    const boundary = harness.rawBytes(pane).length;
    expect(() => harness.resize(pane, 0, 24)).toThrow();
    harness.resize(pane, 40, 24);
    harness.sendKeys(pane, "a");
    const resized = await harness.visible(pane, "resized", "24 40", "!");
    expect(resized.split("\n")[0]?.[39]).toBe("!");
    expect(harness.dimensions(pane)).toEqual({ columns: 40, rows: 24 });
    expect(harness.resizeHistory(pane)).toEqual([{ byteOffset: boundary, columns: 40, rows: 24 }]);
    harness.sendKeys(pane, "b");
    await harness.visible(pane, "margin", "MARGIN 24 40", "!");
    expect(harness.screen(pane).split("\n")[0]?.[34]).toBe("!");
    const replay = await createTerminalCore(76, 30);
    try {
      replayTerminal(replay, harness.rawBytes(pane), harness.resizeHistory(pane));
      expect(gridText(snapshotGrid(replay))).toBe(harness.screen(pane));
    } finally {
      replay.dispose();
    }
    harness.sendKeys(pane, "q");
    await harness.exited(pane, 0, { requireProfileClosed: false });
    expect(readFileSync(pane.exitFile, "utf8")).toBe("0\n");
    expect(statSync(pane.exitFile).mode & 0o777).toBe(0o600);
    await expect(harness.exited(pane, 0)).rejects.toThrow("App profile did not close");
  } finally {
    harness.stop();
    rmSync(directory, { recursive: true, force: true });
  }
}, 15000);

test("resize before core startup is replayed and stop reaps every live PTY", async () => {
  const directory = mkdtempSync(join(tmpdir(), "stop-"));
  const harness = openHarness(directory);
  try {
    const pids: number[] = [];
    for (const name of ["first", "second"]) {
      const pane = harness.launchCommand(name, [
        "/bin/sh",
        "-c",
        "trap '' TERM; echo PID=$$; read -r input; stty size; read -r input",
      ]);
      harness.resize(pane, 40, 24);
      await harness.visible(pane, "running", "PID=");
      harness.sendKeys(pane, "Enter");
      const screen = await harness.visible(pane, "kernel", "24 40");
      const pid = Number(/PID=(\d+)/.exec(screen)?.[1]);
      expect(pid).toBeGreaterThan(1);
      process.kill(pid, 0);
      pids.push(pid);
    }
    harness.stop();
    for (const pid of pids) {
      await until("shell reaped", () => {
        try {
          process.kill(pid, 0);
        } catch (error) {
          if (error instanceof Error && "code" in error && error.code === "ESRCH") return true;
          throw error;
        }
        return undefined;
      });
    }
  } finally {
    harness.stop();
    rmSync(directory, { recursive: true, force: true });
  }
}, 15000);

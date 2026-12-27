// Observe and steer one native UI process for the Slice 3 command journeys.
// A failed step keeps its frame and never hides the steps after it.
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { until } from "./fixture-terminal.ts";
import { encodeTerminalKeys } from "./wterm-key-encoder.ts";
import { renderOriginal } from "./wterm-original-capture.ts";
import type { ManagedPty } from "./wterm-pty-session.ts";
import {
  gridText,
  snapshotGrid,
  type GridDimensions,
  type TerminalGrid,
} from "./wterm-terminal-core.ts";

export const commandStates = [
  "01-btw-empty",
  "02-btw-pending",
  "03-btw-answered",
  "04-btw-error",
  "05-btw-copy",
  "06-compact-success",
  "07-compact-busy",
  "08-fork-success",
  "09-fork-refusal",
  "10-close",
  "11-archive-dialog",
  "12-picker-archived-hidden",
  "13-picker-archived-shown",
  "14-core-transcript",
] as const;
export type CommandState = (typeof commandStates)[number];

const sidePanelTitle = "Side chat";
const boxDrawing = /[\u2500-\u259f]/g;

export function flatten(text: string): string {
  return text.replace(boxDrawing, " ").replace(/\s+/g, " ").trim();
}

export interface ScreenView {
  readonly raw: string;
  readonly all: string;
  /** The transcript side. Empty when the side chat covers the screen. */
  readonly main: string;
  /** The side chat. Empty when it is closed. */
  readonly panel: string;
}

/** Splits a frame at the side chat's left edge so wrapped rows of one side never join the other. */
export function splitScreen(raw: string): ScreenView {
  const lines = raw.split("\n");
  const title = lines.find(
    (line) => line.includes(sidePanelTitle) && /\[(split|full)\]/.test(line),
  );
  const all = flatten(raw);
  if (!title) return { raw, all, main: all, panel: "" };
  const left = title.indexOf(sidePanelTitle);
  const cut = (from: number, to?: number): string =>
    flatten(lines.map((line) => line.slice(from, to)).join("\n"));
  return title.includes("[full]")
    ? { raw, all, main: "", panel: all }
    : { raw, all, main: cut(0, left), panel: cut(left) };
}

/** The status bar stacks "Interrupt turn" over "Running", which flattens into a false refusal. */
export function saysTurnIsRunning(text: string): boolean {
  return /turn ?running|turn is (already |still )?running/i.test(
    text.replaceAll("Interrupt turn", ""),
  );
}

/** Texts the terminal received through OSC 52, in the order they arrived. */
export function clipboardWrites(bytes: Uint8Array): readonly string[] {
  const text = Buffer.from(bytes).toString("latin1");
  return Array.from(text.matchAll(/\x1b\]52;[a-z]*;([A-Za-z0-9+/=]+)(?:\x07|\x1b\\)/g), (match) =>
    Buffer.from(match[1] ?? "", "base64").toString("utf8"),
  );
}

export interface StepFailure {
  readonly step: string;
  readonly states: readonly CommandState[];
  readonly error: string;
}

interface DriverContext {
  readonly pty: ManagedPty;
  readonly grid: GridDimensions;
  readonly gateway: Bun.Subprocess;
  readonly log: string;
  /** Holds this grid's private text frames and failures. */
  readonly evidence: string;
  /** Holds the named PNG cells of every grid. */
  readonly captures: string;
  readonly chrome: string;
  readonly sourceHead: string;
  readonly binarySha512: string;
}

interface PendingCapture {
  readonly checkpoint: string;
  readonly output: string;
  readonly bytes: Uint8Array;
  readonly grid: TerminalGrid;
}

export class CommandDriver {
  readonly completed: string[] = [];
  readonly failures: StepFailure[] = [];
  readonly captured: string[] = [];
  private readonly pending: PendingCapture[] = [];
  private lastFrame = "";

  constructor(readonly context: DriverContext) {
    mkdirSync(join(context.evidence, "failures"), { recursive: true, mode: 0o700 });
  }

  /** 120 columns docks the side chat. The two narrow grids give it the whole screen. */
  get split(): boolean {
    return this.context.grid.columns >= 120;
  }

  send(...keys: string[]): void {
    const { pty } = this.context;
    pty.pty.write(encodeTerminalKeys(keys, { cursorKeysApp: pty.core?.cursorKeysApp() }));
  }

  /** One write per character, so a focus change between keys can lose or misroute one. */
  async type(text: string): Promise<void> {
    for (const character of text) {
      this.send("-l", character);
      await Bun.sleep(15);
    }
  }

  screen(): ScreenView {
    const { pty, gateway } = this.context;
    assert(
      pty.core && pty.proc.exitCode === null && pty.proc.signalCode === null,
      "native UI PTY exited",
    );
    assert(gateway.exitCode === null && gateway.signalCode === null, "gateway exited");
    this.lastFrame = gridText(snapshotGrid(pty.core));
    return splitScreen(this.lastFrame);
  }

  async observe(
    label: string,
    ready: (view: ScreenView) => boolean,
    milliseconds: number = 10_000,
  ): Promise<ScreenView> {
    const view = await until(
      label,
      (): ScreenView | undefined => {
        const current = this.screen();
        return ready(current) ? current : undefined;
      },
      milliseconds,
    );
    writeFileSync(join(this.context.evidence, label + ".txt"), view.raw, { mode: 0o600 });
    return view;
  }

  visible(label: string, ...texts: string[]): Promise<ScreenView> {
    return this.observe(label, (view) => texts.every((text) => view.all.includes(text)));
  }

  log(): string {
    return readFileSync(this.context.log, "utf8");
  }

  async logged(label: string, offset: number, pattern: RegExp): Promise<void> {
    await until(label, () => (pattern.test(this.log().slice(offset)) ? true : undefined));
  }

  signalFixture(): void {
    this.context.gateway.kill("SIGUSR1");
  }

  /**
   * Waits for a frame that satisfies `ready` with no output for a moment, then keeps its bytes and
   * cells together. Spinners and toasts never settle for long, so this doesn't wait for a still screen.
   */
  async capture(state: CommandState, ready: (view: ScreenView) => boolean): Promise<ScreenView> {
    let size = -1;
    const view = await until(`${state} capture`, (): ScreenView | undefined => {
      const bytes = this.context.pty.rawBytes().length;
      const quiet = bytes === size;
      size = bytes;
      const current = this.screen();
      return quiet && ready(current) ? current : undefined;
    });
    const { sourceHead, grid, captures, evidence } = this.context;
    const cell = `${sourceHead.slice(0, 12)}-${state}-${grid.columns}x${grid.rows}`;
    this.keepFrame(cell, captures);
    writeFileSync(join(evidence, state + ".txt"), view.raw, { mode: 0o600 });
    return view;
  }

  private keepFrame(checkpoint: string, output: string): void {
    const { core } = this.context.pty;
    assert(core, "no terminal core");
    const bytes = this.context.pty.rawBytes();
    this.pending.push({ checkpoint, output, bytes, grid: snapshotGrid(core) });
  }

  async step(
    name: string,
    states: readonly CommandState[],
    run: () => Promise<void>,
  ): Promise<void> {
    try {
      await this.noticesGone();
      await run();
      this.completed.push(name);
    } catch (error) {
      this.failures.push({ step: name, states, error: String(error) });
      const output = join(this.context.evidence, "failures");
      const file = name.replace(/[^\w]+/g, "-");
      writeFileSync(join(output, file + ".txt"), this.lastFrame, { mode: 0o600 });
      if (this.context.pty.proc.exitCode === null) {
        this.keepFrame(file, output);
        await this.dismissOverlays();
      }
    }
  }

  /** A notice lasts twelve seconds. An earlier one would cover the next state's picture. */
  private async noticesGone(): Promise<void> {
    const notice = /\u2503 .* x +\u2503/;
    await until("notices to clear", () => (notice.test(this.screen().raw) ? undefined : true), 15_000);
  }

  /** Escape on a bare transcript arms the interrupt, so only a visible overlay gets one. */
  private async dismissOverlays(): Promise<void> {
    const overlay = /Side chat|Sessions F6|Search sessions|Fork session|Archive this session/;
    for (let attempt = 0; attempt < 4 && overlay.test(this.screen().all); attempt++) {
      this.send("Escape");
      await Bun.sleep(300);
    }
  }

  /** Chrome takes seconds per cell, so it runs after the last action. */
  async renderCaptures(): Promise<void> {
    const { chrome, sourceHead, binarySha512, grid } = this.context;
    for (const cell of this.pending.splice(0)) {
      await renderOriginal({ ...cell, ...grid, chrome, sourceHead, binarySha512, grid: cell.grid });
      if (cell.output === this.context.captures) this.captured.push(cell.checkpoint + ".png");
    }
  }
}

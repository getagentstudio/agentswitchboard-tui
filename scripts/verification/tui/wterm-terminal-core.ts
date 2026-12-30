import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import type { CellData, CursorState, TerminalRowMetadata, TerminalThemeColors } from "@wterm/core";
import { GhosttyCore } from "@wterm/ghostty";

export const WTERM_EXPECTED_VERSION = "0.6.1";
export const WTERM_RELEASE_COMMIT = "3a6dd93580e5038de4ea32db6c0802d058bf9f89";
export const ADOPTED_TUI_GRIDS = ["120x36", "76x30", "48x24", "48x12", "40x24", "32x24"] as const;
export type AdoptedTuiGrid = (typeof ADOPTED_TUI_GRIDS)[number] | "80x30" | "80x24";

export interface GridDimensions {
  readonly columns: number;
  readonly rows: number;
}

export function isTerminalAxis(value: number | undefined): value is number {
  return value !== undefined && Number.isSafeInteger(value) && value > 0 && value <= 65535;
}

export function checkedDimensions(columns: number, rows: number): GridDimensions {
  if (!isTerminalAxis(columns) || !isTerminalAxis(rows)) {
    throw new RangeError("columns and rows must be integers in 1..65535");
  }
  return { columns, rows };
}

export function parseGridDimensions(grid: AdoptedTuiGrid): GridDimensions {
  const [columns, rows] = grid.split("x");
  return checkedDimensions(Number(columns), Number(rows));
}

export interface TerminalResize extends GridDimensions {
  readonly byteOffset: number;
}

export interface TerminalGrid extends GridDimensions {
  readonly cells: readonly (readonly CellData[])[];
  readonly rowMetadata: readonly (TerminalRowMetadata | null)[];
  readonly cursor: CursorState;
}

export const terminalTheme = {
  foreground: 0xd4d4d4,
  background: 0x1e1e1e,
  cursor: 0xaeafad,
  palette: [
    0x1e1e1e, 0xf44747, 0x6a9955, 0xd7ba7d, 0x569cd6, 0xc586c0, 0x4ec9b0, 0xd4d4d4, 0x808080,
    0xf44747, 0x6a9955, 0xd7ba7d, 0x569cd6, 0xc586c0, 0x4ec9b0, 0xffffff,
  ],
} satisfies TerminalThemeColors;

export function ghosttyWasmBytes(): Buffer {
  return readFileSync(new URL(import.meta.resolve("@wterm/ghostty/ghostty-vt.wasm")));
}

export function installedWtermVersions(): Readonly<Record<string, string>> {
  const versions: Record<string, string> = {};
  for (const name of ["@wterm/core", "@wterm/dom", "@wterm/ghostty"]) {
    const file = new URL("../package.json", import.meta.resolve(name));
    const metadata: unknown = JSON.parse(readFileSync(file, "utf8"));
    assert(metadata && typeof metadata === "object" && "version" in metadata);
    assert.equal(metadata.version, WTERM_EXPECTED_VERSION, name + " version mismatch");
    versions[name] = metadata.version;
  }
  return versions;
}

export async function createTerminalCore(columns: number, rows: number): Promise<GhosttyCore> {
  checkedDimensions(columns, rows);
  const core = await GhosttyCore.load({
    wasmPath: "data:application/wasm;base64," + ghosttyWasmBytes().toString("base64"),
    imageStorageLimit: 0,
  });
  try {
    core.init(columns, rows);
    core.setThemeColors(terminalTheme);
    assert.equal(core.getCols(), columns);
    assert.equal(core.getRows(), rows);
    return core;
  } catch (error) {
    core.dispose();
    throw error;
  }
}

export function snapshotGrid(core: GhosttyCore): TerminalGrid {
  const columns = core.getCols();
  const rows = core.getRows();
  return {
    columns,
    rows,
    cells: Array.from({ length: rows }, (_, row) =>
      Array.from({ length: columns }, (_, column) => ({ ...core.getCell(row, column) })),
    ),
    rowMetadata: Array.from({ length: rows }, (_, row) => core.getRowMetadata(row)),
    cursor: { ...core.getCursor() },
  };
}

export function gridCell(grid: TerminalGrid, row: number, column: number): CellData {
  const cell = grid.cells[row]?.[column];
  if (!cell) throw new RangeError("cell outside terminal grid");
  return cell;
}

export function gridLines(grid: TerminalGrid): readonly string[] {
  return grid.cells.map((row) =>
    row
      .map((cell) =>
        cell.width === 0 || cell.spacerHead ? "" : (cell.chars ?? String.fromCodePoint(cell.char)),
      )
      .join(""),
  );
}

export function gridText(grid: TerminalGrid): string {
  return gridLines(grid)
    .map((line) => line.replace(/ +$/, ""))
    .join("\n");
}

export interface PickerSelection {
  readonly title: string;
  readonly details: string;
}

/** Reads the highlighted two-line row in the Wave 2 native Sessions picker from cell backgrounds. */
export function selectedPickerRow(grid: TerminalGrid): PickerSelection | undefined {
  const lines = gridLines(grid);
  const header = lines.findIndex((line) => line.includes("Sessions") && line.includes("esc"));
  if (header < 0) return undefined;
  const baseBg = grid.cells[header]?.[0]?.bgRgb;
  for (let row = header + 3; row < grid.rows; row++) {
    const cell = grid.cells[row]?.[1];
    const title = (lines[row] ?? "").trim().replace(/\s{2,}\S+$/, "");
    if (!title || !cell || cell.bgRgb === baseBg) continue;
    const details = (lines[row + 1] ?? "").trim();
    return { title, details };
  }
  return undefined;
}

export function replayTerminal(
  core: GhosttyCore,
  bytes: Uint8Array,
  resizes: readonly TerminalResize[],
): void {
  let offset = 0;
  for (const { byteOffset, columns, rows } of resizes) {
    if (!Number.isSafeInteger(byteOffset) || byteOffset < offset || byteOffset > bytes.length) {
      throw new RangeError("invalid terminal resize byteOffset");
    }
    checkedDimensions(columns, rows);
    core.writeRaw(bytes.subarray(offset, byteOffset));
    core.resize(columns, rows);
    offset = byteOffset;
  }
  core.writeRaw(bytes.subarray(offset));
}

interface EngineQualification {
  readonly versions: Readonly<Record<string, string>>;
  readonly wtermRelease: string;
  readonly wasmSha512: string;
  readonly darkResponse: string;
  readonly lightResponse: string;
  readonly reflow: readonly string[];
  readonly altScreen: readonly boolean[];
}

export async function qualifyWtermEngine(): Promise<EngineQualification> {
  const versions = installedWtermVersions();
  assert.equal("document" in globalThis, false);
  const core = await createTerminalCore(16, 8);
  try {
    core.writeString("\x1b[?996n");
    const darkResponse = core.getResponse();
    assert.equal(darkResponse, "\x1b[?997;1n");
    core.setThemeColors({ ...terminalTheme, background: 0xffffff });
    core.writeString("\x1b[?996n");
    const lightResponse = core.getResponse();
    assert.equal(lightResponse, "\x1b[?997;2n");
    core.setThemeColors(terminalTheme);

    core.writeString("1234567890abcdefghij");
    assert.equal(core.getRowMetadata(0)?.wrapsToNext, true);
    core.resize(12, 6);
    const reflow = gridLines(snapshotGrid(core)).slice(0, 2);
    assert.deepEqual(reflow, ["1234567890ab", "cdefghij    "]);
    core.writeString("\x1b[?1049h");
    const altScreen = [core.usingAltScreen()];
    core.writeString("\x1b[H\x1b[31;44;1;2mN\x1b[0m\x1b[38;2;18;52;86;48;2;101;67;33mT");
    const named = core.getCell(0, 0);
    assert.equal(named.fgRgb, 0xf44747);
    assert.equal(named.bgRgb, 0x569cd6);
    assert.equal(named.flags & 3, 3);
    assert.equal(core.getCell(0, 1).fgRgb, 0x123456);
    assert.equal(core.getCell(0, 1).bgRgb, 0x654321);
    for (const glyph of ["📂", "✉️", "界"]) {
      core.writeString("\x1b[0m\x1b[2;1H" + glyph + "X");
      const cell = core.getCell(1, 0);
      assert.equal(cell.chars ?? String.fromCodePoint(cell.char), glyph);
      assert.equal(cell.width, 2);
      assert.equal(core.getCell(1, 1).width, 0);
      assert.equal(core.getCell(1, 2).char, 88);
    }
    core.writeString("\x1b[?u\x1b[>1u\x1b[?u");
    assert.equal(core.getResponse(), "\x1b[?0u");
    assert.equal(core.kittyKeyboardFlags(), 1);
    assert.equal(core.getResponse(), "\x1b[?1u");
    core.writeString("\x1b[3;5H\x1b[6n\x1b[c\x1b]10;?\x1b\\\x1b]11;?\x1b\\");
    assert.equal(core.getResponse(), "\x1b[3;5R");
    assert.equal(core.getResponse(), "\x1b[?1;2c");
    assert.equal(core.getResponse(), "\x1b]10;rgb:d4d4/d4d4/d4d4\x1b\\");
    assert.equal(core.getResponse(), "\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\");
    assert.equal(core.getResponse(), null);
    core.writeString("\x1b[?1049l");
    altScreen.push(core.usingAltScreen());
    assert.deepEqual(altScreen, [true, false]);
    return {
      versions,
      wtermRelease: WTERM_RELEASE_COMMIT,
      darkResponse,
      lightResponse,
      reflow,
      altScreen,
      wasmSha512: createHash("sha512").update(ghosttyWasmBytes()).digest("hex"),
    };
  } finally {
    core.dispose();
  }
}

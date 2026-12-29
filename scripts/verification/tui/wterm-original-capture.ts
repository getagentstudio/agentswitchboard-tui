import { checkInterfaceWords } from "./interface-words.ts";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { ChromeDevtools, startCaptureChrome, protocolObject, protocolString } from "./chrome-devtools.ts";
import {
  createTerminalCore,
  ghosttyWasmBytes,gridLines,
  installedWtermVersions,
  replayTerminal,
  snapshotGrid,
  terminalTheme,
  WTERM_EXPECTED_VERSION,
  checkedDimensions,
  isTerminalAxis,
  type GridDimensions,
  type TerminalGrid,
  type TerminalResize,
} from "./wterm-terminal-core.ts";

export interface OriginalCapture extends GridDimensions {
  readonly chrome: string;
  readonly output: string;
  readonly bytes: Uint8Array;
  readonly initialColumns?: number;
  readonly initialRows?: number;
  readonly checkpoint: string;
  readonly sourceHead: string;
  readonly binarySha512: string;
  readonly grid?: TerminalGrid;
  readonly resizes?: readonly TerminalResize[];
}

type CaptureGeometry = Pick<
  OriginalCapture,
  "columns" | "rows" | "initialColumns" | "initialRows" | "resizes"
>;

export function resolveOriginalInitialDimensions(options: CaptureGeometry): GridDimensions {
  const { columns, rows, initialColumns, initialRows } = options;
  const final = checkedDimensions(columns, rows);
  if (options.resizes?.length) {
    if (!isTerminalAxis(initialColumns) || !isTerminalAxis(initialRows)) {
      throw new Error(
        "renderOriginal requires explicit initialColumns and initialRows when resizes is non-empty",
      );
    }
    return { columns: initialColumns, rows: initialRows };
  }
  if (
    (initialColumns !== undefined || initialRows !== undefined) &&
    (initialColumns !== columns || initialRows !== rows)
  ) {
    throw new Error(
      "initialColumns and initialRows must both match the final viewport without resizes",
    );
  }
  return final;
}

function assetServer(viewport: GridDimensions): Bun.Server<undefined> {
  const roots = new Map(
    ["core", "dom", "ghostty"].map((name) => [
      name,
      new URL("../", import.meta.resolve("@wterm/" + name)),
    ]),
  );
  const html = `<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="/dom/src/terminal.css">
<style>html,body{margin:0;background:#1e1e1e}
#terminal{--term-font-size:16px;--term-line-height:20px;font:16px Menlo,monospace;line-height:20px;
width:${viewport.columns}ch;height:${viewport.rows * 20}px;padding:0;border-radius:0;box-shadow:none}</style>
<script type="importmap">{"imports":{"@wterm/core":"/core/dist/index.js"}}</script><div id="terminal"></div>`;
  return Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request: Request): Response {
      const path = new URL(request.url).pathname;
      if (path === "/") return new Response(html, { headers: { "Content-Type": "text/html" } });
      const match =
        /^\/(core|dom|ghostty)\/(dist\/[\w.-]+\.js|src\/terminal\.css|wasm\/ghostty-vt\.wasm)$/.exec(
          path,
        );
      const root = match && roots.get(match[1]);
      if (!match || !root) return new Response(null, { status: 404 });
      const type = path.endsWith(".wasm")
        ? "application/wasm"
        : path.endsWith(".css")
          ? "text/css"
          : "text/javascript";
      return new Response(Bun.file(new URL(match[2], root)), { headers: { "Content-Type": type } });
    },
  });
}

function renderScript(options: OriginalCapture, initial: GridDimensions): string {
  const payload = Buffer.from(options.bytes).toString("base64");
  // CDP evaluates this in a fresh page. Paint waits for fonts and the renderer's frame queue.
  return `(async () => {
    const { WTerm } = await import("/dom/dist/index.js");
    const { GhosttyCore } = await import("/ghostty/dist/index.js");
    await document.fonts.ready;
    const core = await GhosttyCore.load({wasmPath:"/ghostty/wasm/ghostty-vt.wasm", imageStorageLimit:0});
    const terminal = new WTerm(document.getElementById("terminal"), {
      core, cols:${initial.columns}, rows:${initial.rows}, autoResize:false, cursorBlink:false, renderer:"dom"
    });
    await terminal.init();
    terminal.setThemeColors(${JSON.stringify(terminalTheme)});
    const bytes = Uint8Array.from(atob("${payload}"), c => c.charCodeAt(0));
    let offset = 0;
    for (const resize of ${JSON.stringify(options.resizes ?? [])}) {
      terminal.write(bytes.subarray(offset,resize.byteOffset));
      terminal.resize(resize.columns,resize.rows);
      offset = resize.byteOffset;
    }
    terminal.write(bytes.subarray(offset));
    const columns = core.getCols(), rows = core.getRows();
    const rowHeight = parseFloat(getComputedStyle(terminal.element).getPropertyValue("--term-row-height"));
    if (!(rowHeight > 0)) throw new Error("Invalid renderer row height");
    terminal.element.style.height = rows * rowHeight + "px";
    terminal.element.scrollTop = 0;
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    const {width,height} = terminal.element.getBoundingClientRect();
    if (Math.abs(height - rows * rowHeight) > 0.01) throw new Error("Terminal rows clipped");
    const cells = Array.from({length:rows}, (_,r) =>
      Array.from({length:columns}, (_,c) => ({...core.getCell(r,c)})));
    return {columns,rows,width,height,cells};
  })()`;
}

function sha512(bytes: Uint8Array): string {
  return createHash("sha512").update(bytes).digest("hex");
}

export async function renderOriginal(options: OriginalCapture): Promise<unknown> {
  const initialViewport = resolveOriginalInitialDimensions(options);
  const { columns, rows, output, checkpoint } = options;
  const viewport = { columns, rows };
  const resizes = options.resizes ?? [];
  installedWtermVersions();
  const core = await createTerminalCore(initialViewport.columns, initialViewport.rows);
  let grid: TerminalGrid;
  try {
    replayTerminal(core, options.bytes, resizes);
    grid = snapshotGrid(core);
    checkInterfaceWords(gridLines(grid),checkpoint);
    assert.equal(grid.columns, columns, "final column count differs from replay");
    assert.equal(grid.rows, rows, "final row count differs from replay");
    if (options.grid)
      assert.deepEqual(grid.cells, options.grid.cells, "supplied grid differs from replay");
  } finally {
    core.dispose();
  }

  mkdirSync(output, { recursive: true, mode: 0o700 });
  const server = assetServer(viewport);
  let chrome: ChromeDevtools | undefined;
  try {
    const started = await startCaptureChrome(
      () => new ChromeDevtools(options.chrome, output),
      server.url.href,
    );
    chrome = started.chrome;
    const session = started.session;
    const evaluation = await chrome.send(
      "Runtime.evaluate",
      {
        expression: renderScript(options, initialViewport),
        awaitPromise: true,
        returnByValue: true,
      },
      session,
    );
    if (evaluation.exceptionDetails)
      throw new Error("Renderer failed: " + JSON.stringify(evaluation.exceptionDetails));
    const rendered = protocolObject(protocolObject(evaluation.result).value);
    assert.equal(rendered.columns, columns, "browser column count mismatch");
    assert.equal(rendered.rows, rows, "browser row count mismatch");
    // CDP serializes cells as JSON, omitting optional properties with undefined values.
    assert.deepEqual(
      rendered.cells,
      JSON.parse(JSON.stringify(grid.cells)),
      "browser cells differ from headless replay",
    );
    const { width, height } = rendered;
    assert(typeof width === "number" && width > 0 && typeof height === "number" && height > 0);
    const screenshot = await chrome.send(
      "Page.captureScreenshot",
      {
        format: "png",
        captureBeyondViewport: true,
        clip: { x: 0, y: 0, width, height, scale: 1 },
      },
      session,
    );
    const png = Buffer.from(protocolString(screenshot.data), "base64");
    assert.equal(png.subarray(0, 8).toString("hex"), "89504e470d0a1a0a", "invalid PNG");
    const receipt = {
      kind: "original-wterm-dom-png",
      sourceHead: options.sourceHead,
      binarySha512: options.binarySha512,
      checkpoint,
      initialViewport,
      viewport,
      resizes,
      width,
      height,
      cellsCompared: columns * rows,
      renderer:
        "@wterm/dom" + WTERM_EXPECTED_VERSION + " + @wterm/ghostty" + WTERM_EXPECTED_VERSION,
      physicalTerminal: false,
      wasmSha512: sha512(ghosttyWasmBytes()),
      pngSha512: sha512(png),
      ptySha512: sha512(options.bytes),
      chromeBinarySha512: sha512(readFileSync(options.chrome)),
    };
    const prefix = join(output, checkpoint);
    writeFileSync(prefix + ".png", png, { mode: 0o600 });
    writeFileSync(prefix + ".ansi", options.bytes, { mode: 0o600 });
    writeFileSync(prefix + ".original.json", JSON.stringify(receipt, null, 2) + "\n", {
      mode: 0o600,
    });
    return receipt;
  } finally {
    try {
      await chrome?.close();
    } finally {
      await server.stop(true);
    }
  }
}

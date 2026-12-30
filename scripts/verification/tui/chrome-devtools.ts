/* oxlint-disable no-restricted-globals -- T-0368 */
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import type { Writable } from "node:stream";

interface PendingCommand {
  readonly resolve: (data: unknown) => void;
  readonly reject: (error: Error) => void;
}

export function protocolObject(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("Invalid DevTools response");
  return Object.fromEntries(Object.entries(value));
}

export function protocolString(value: unknown): string {
  if (typeof value !== "string" || !value) throw new Error("Missing DevTools response field");
  return value;
}

/** Private, NUL-framed CDP pipes. Chrome never exposes a debugging port or uses the user's profile. */
export class ChromeDevtools {
  private readonly child: ChildProcess;
  private readonly profile: string;
  private readonly input: Writable;
  private readonly stopped: Promise<void>;
  private readonly pending = new Map<string | number, PendingCommand>();
  private failure?: Error;
  private sequence = 0;

  constructor(binary: string, output: string) {
    this.profile = mkdtempSync(join(output, "capture-profile-"));
    try {
      this.child = spawn(
        binary,
        [
          "--headless=new",
          "--disable-gpu",
          "--disable-background-networking",
          "--no-first-run",
          "--remote-debugging-pipe",
          "--user-data-dir=" + this.profile,
          "about:blank",
        ],
        { stdio: ["ignore", "ignore", "pipe", "pipe", "pipe"] },
      );
    } catch (error) {
      rmSync(this.profile, { recursive: true, force: true });
      throw error;
    }
    let stderr = "";
    this.child.stderr?.setEncoding("utf8").on("data", (data: string) => {
      stderr = (stderr + data).slice(-2048);
    });
    this.stopped = new Promise((resolve) => {
      this.child.once("error", (error) => {
        this.fail(error);
        resolve();
      });
      this.child.once("exit", (code, signal) => {
        this.fail(new Error("Chrome exited " + (signal ?? code) + " " + stderr));
        resolve();
      });
    });
    const input = this.child.stdio[3];
    const outputPipe = this.child.stdio[4];
    if (!input || !("write" in input) || !outputPipe || !("setEncoding" in outputPipe)) {
      this.child.kill("SIGKILL");
      rmSync(this.profile, { recursive: true, force: true });
      throw new Error("Chrome DevTools pipes unavailable");
    }
    this.input = input;
    input.on("error", (error: Error) => this.fail(error));
    outputPipe.on("error", (error: Error) => this.fail(error));
    let buffer = "";
    outputPipe.setEncoding("utf8").on("data", (data: string) => {
      buffer += data;
      let end = buffer.indexOf("\0");
      while (end !== -1) {
        try {
          this.receive(protocolObject(JSON.parse(buffer.slice(0, end))));
        } catch (error) {
          this.fail(error instanceof Error ? error : new Error(String(error)));
        }
        buffer = buffer.slice(end + 1);
        end = buffer.indexOf("\0");
      }
    });
  }

  private receive(message: Record<string, unknown>): void {
    const key =
      typeof message.id === "number" ? message.id : message.sessionId + ":" + message.method;
    const command = this.pending.get(key);
    if (!command) return;
    if (message.error) command.reject(new Error(JSON.stringify(message.error)));
    else command.resolve(message.result);
  }

  private fail(error: Error): void {
    this.failure = error;
    for (const command of this.pending.values()) command.reject(error);
  }

  private async waitFor(key: number | string, method: string): Promise<unknown> {
    if (this.failure) throw this.failure;
    const { promise, resolve, reject } = Promise.withResolvers<unknown>();
    this.pending.set(key, { resolve, reject });
    const deadline = setTimeout(() => reject(new Error("DevTools deadline: " + method)), 15000);
    try {
      return await promise;
    } finally {
      clearTimeout(deadline);
      this.pending.delete(key);
    }
  }

  async send(
    method: string,
    params: Record<string, unknown> = {},
    sessionId?: string,
  ): Promise<Record<string, unknown>> {
    if (this.failure) throw this.failure;
    const id = ++this.sequence;
    const reply = this.waitFor(id, method);
    this.input.write(JSON.stringify({ id, method, params, sessionId }) + "\0");
    return protocolObject(await reply);
  }

  async loadPage(url: string): Promise<string> {
    const { targetId } = await this.send("Target.createTarget", { url: "about:blank" });
    const session = protocolString(
      (
        await this.send("Target.attachToTarget", {
          targetId: protocolString(targetId),
          flatten: true,
        })
      ).sessionId,
    );
    await this.send("Page.enable", {}, session);
    const [navigation] = await Promise.all([
      this.send("Page.navigate", { url }, session),
      this.waitFor(session + ":Page.loadEventFired", "Page.loadEventFired"),
    ]);
    if (navigation.errorText) throw new Error(String(navigation.errorText));
    return session;
  }

  async close(): Promise<void> {
    const deadline = setTimeout(() => this.child.kill("SIGKILL"), 3000);
    try {
      try {
        await this.send("Browser.close");
      } catch {
        if (this.child.exitCode === null) this.child.kill("SIGTERM");
      }
      await this.stopped;
    } finally {
      clearTimeout(deadline);
      rmSync(this.profile, { recursive: true, force: true });
    }
  }
}

// macOS can launch a transient code-signing clone without its framework.
// Retry only that startup fault. Rendering and capture run exactly once.
export async function startCaptureChrome<T extends Pick<ChromeDevtools, "loadPage" | "close">>(
  launch: () => T,
  url: string,
): Promise<{ chrome: T; session: string }> {
  const start = async () => {
    const chrome = launch();
    try {
      return { chrome, session: await chrome.loadPage(url) };
    } catch (error) {
      await chrome.close();
      throw error;
    }
  };
  for (let attempt = 1; ; attempt++) {
    try {
      return await start();
    } catch (error) {
      if (attempt >= 3 || !(error instanceof Error) ||
          !/^Chrome exited SIGABRT dyld\[\d+\]: Library not loaded: [^\n]*Google Chrome Framework/.test(error.message) ||
          !error.message.includes("com.google.Chrome.code_sign_clone/")) throw error;
      console.warn(`Chrome startup failed (dyld missing Chrome Framework in code_sign_clone). Trying launch ${attempt + 1} of 3.`);
    }
  }
}

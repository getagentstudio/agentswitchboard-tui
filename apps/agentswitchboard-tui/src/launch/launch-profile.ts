import { lstatSync, mkdtempSync, mkdirSync, realpathSync, rmSync } from "node:fs";
import os from "node:os";
import { isAbsolute, join } from "node:path";

export interface LaunchProfile {
  readonly root: string;
  readonly home: string;
  readonly temporary: string;
  close(): void;
}

function isPrivateDirectory(path: string): boolean {
  try {
    const info = lstatSync(path);
    return info.isDirectory() && info.uid === process.getuid?.() && (info.mode & 0o077) === 0;
  } catch {
    return false;
  }
}

function checkPrivate(path: string): void {
  if (!isPrivateDirectory(path)) throw new Error("A private, user-owned profile directory is required");
}

// HOME is supplied by the launcher. Only its shared cache parent may be world-readable.
function checkCacheParent(path: string): void {
  const info = lstatSync(path);
  if (!info.isDirectory() || info.uid !== process.getuid?.() || (info.mode & 0o022) !== 0)
    throw new Error("An owner-controlled cache directory is required");
}

function profileParent(): string {
  const temporary = process.env.TMPDIR;
  if (temporary && isAbsolute(temporary)) {
    try {
      const resolved = realpathSync(temporary);
      if (resolved !== "/tmp" && resolved !== "/private/tmp" && isPrivateDirectory(resolved)) return resolved;
    } catch {
      // An unavailable TMPDIR falls back to the checked profile cache.
    }
  }
  let parent = process.env.HOME;
  if (!parent || !isAbsolute(parent)) throw new Error("An absolute HOME is required");
  for (const name of [".cache", "agentswitchboard-tui", "profiles"]) {
    parent = join(parent, name);
    try {
      mkdirSync(parent, { mode: 0o700 });
    } catch (error) {
      if (!(error instanceof Error && "code" in error && error.code === "EEXIST")) throw error;
    }
    if (name === ".cache") checkCacheParent(parent);
    else checkPrivate(parent);
  }
  return parent;
}

export function isolateLaunchProfile(): LaunchProfile {
  const originalDirectory = process.cwd();
  const platformHomedir = os.homedir;
  const root = mkdtempSync(join(profileParent(), "agentswitchboard-tui-"));
  checkPrivate(root);
  const home = join(root, "home");
  const temporary = join(root, "tmp");
  const neutralDirectory = join(root, "cwd");

  for (const name of Object.keys(process.env)) {
    if (/^(OPENCODE_|CLAUDE_CODE_SSE_PORT$|ZED_TERM$)|^(HTTP|HTTPS|ALL|NO)_PROXY$/i.test(name)) {
      delete process.env[name];
    }
  }

  if (process.env.TERM_PROGRAM?.toLowerCase() === "zed") delete process.env.TERM_PROGRAM;
  delete process.env.VISUAL;
  delete process.env.EDITOR;

  for (const directory of [home, temporary, neutralDirectory]) mkdirSync(directory, { mode: 0o700 });
  process.env.XDG_CONFIG_HOME = join(root, "config");
  process.env.XDG_DATA_HOME = join(root, "data");
  process.env.XDG_CACHE_HOME = join(root, "cache");
  process.env.XDG_STATE_HOME = join(root, "state");
  process.env.XDG_RUNTIME_DIR = join(root, "runtime");
  mkdirSync(process.env.XDG_RUNTIME_DIR, { mode: 0o700 });
  process.env.HOME = home;
  // Bun caches the process home before the managed launch can change HOME.
  Object.defineProperty(os, "homedir", { value: (): string => home });
  process.env.OPENCODE_TEST_HOME = home;
  process.env.TMPDIR = temporary;
  process.chdir(neutralDirectory);

  return {
    root,
    home,
    temporary,
    close(): void {
      Object.defineProperty(os, "homedir", { value: platformHomedir });
      process.chdir(originalDirectory);
      rmSync(root, { recursive: true });
    },
  };
}

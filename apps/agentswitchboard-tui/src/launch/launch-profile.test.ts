import { test, expect } from "bun:test";
import { statSync, chmodSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { isolateLaunchProfile } from "#app/launch/launch-profile";
import os from "node:os";

for (const mode of ["missing", 0o700, 0o755, 0o775, 0o707, "link", "file", "app", "profiles"] as const) {
  test("fallback profile cache " + String(mode), (): void => {
    const env = { ...process.env };
    const home = mkdtempSync(join(tmpdir(), "cache-parent-"));
    const cache = join(home, ".cache");
    try {
      process.env.HOME = home;
      delete process.env.TMPDIR;
      if (mode === "link") symlinkSync(home, cache);
      else if (mode === "file") writeFileSync(cache, "");
      else if (mode !== "missing") {
        mkdirSync(cache);
        chmodSync(cache, typeof mode === "number" ? mode : 0o755);
        if (mode === "app" || mode === "profiles") {
          const app = join(cache, "agentswitchboard-tui");
          mkdirSync(app, { mode: 0o700 });
          const child = mode === "app" ? app : join(app, "profiles");
          if (child !== app) mkdirSync(child);
          chmodSync(child, 0o755);
        }
      }
      if (mode === "missing" || mode === 0o700 || mode === 0o755) {
        const profile = isolateLaunchProfile();
        try {
          expect(profile.root.startsWith(join(cache, "agentswitchboard-tui", "profiles") + "/")).toBe(true);
          expect(statSync(profile.root).mode & 0o777).toBe(0o700);
          expect(os.homedir()).toBe(profile.home);
        } finally {
          profile.close();
        }
      } else expect(isolateLaunchProfile).toThrow();
    } finally {
      for (const name of Object.keys(process.env)) if (!(name in env)) delete process.env[name];
      Object.assign(process.env, env);
      rmSync(home, { recursive: true, force: true });
    }
  });
}

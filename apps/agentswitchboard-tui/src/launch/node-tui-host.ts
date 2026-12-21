import type {
  TuiRuntimePorts,
  TuiScreenHostPort,
  TuiSignalPort,
} from "#app/launch/tui-runtime-ports";
import {
  createSystemClockScheduler,
  createSystemEntropyPort,
} from "#app/launch/system-clock-scheduler";
import { portableTextMetrics } from "#app/session/text-width-metrics";
import { materializeStage1Plugin } from "#app/plugins/plugin-materializer";

export function createNodeScreenHostPort(): TuiScreenHostPort {
  return {
    materializePlugin: materializeStage1Plugin,
    async runScreen(input, profile, signal): Promise<void> {
      // The launch transport must already guard fetch and WebSocket when these modules evaluate.
      const { run } = await import("#opencode-tui");
      const { Global } = await import("#opencode-global");
      const { Effect } =
        await import("../../../../vendors/opencode/packages/tui/node_modules/effect/dist/index.js");
      const { layer } =
        await import("../../../../vendors/opencode/packages/cli/node_modules/@effect/platform-node/dist/NodeFileSystem.js");
      await Effect.runPromise(
        run(input).pipe(
          Effect.provide(Global.layerWith({ home: profile.home, tmp: profile.temporary })),
          Effect.provide(layer),
        ),
        { signal },
      );
    },
  };
}

export function createNodeSignalPort(): TuiSignalPort {
  return {
    onResetScreenStream(listener): () => void {
      process.on("SIGUSR2", listener);
      return (): void => {
        process.off("SIGUSR2", listener);
      };
    },
  };
}

export function createNodeTuiRuntime(): TuiRuntimePorts {
  return {
    clock: createSystemClockScheduler(),
    entropy: createSystemEntropyPort(),
    textMetrics: portableTextMetrics,
    screenHost: createNodeScreenHostPort(),
    signals: createNodeSignalPort(),
    processId: process.pid,
  };
}

import stringWidth from "../../../../vendors/opencode/packages/tui/node_modules/string-width/index.js";
import type { TextMetrics } from "#app/session/text-width-metrics";

export const vendoredStringWidthMetrics: TextMetrics = { measureWidth: stringWidth };

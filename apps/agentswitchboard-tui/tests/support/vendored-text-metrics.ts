import stringWidth from "../../../../vendors/opencode/node_modules/.bun/string-width@8.2.2/node_modules/string-width/index.js";
import type { TextMetrics } from "#app/session/text-width-metrics";

export const vendoredStringWidthMetrics: TextMetrics = { measureWidth: stringWidth };

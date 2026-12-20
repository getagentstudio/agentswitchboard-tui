import { isEastAsianWideOrFullwidth } from "./generated-wide-ranges.ts";

export interface TextMetrics {
  measureWidth(text: string): number;
}

const segments = new Intl.Segmenter(undefined, { granularity: "grapheme" });
const invisible =
  /[\p{Default_Ignorable_Code_Point}\p{Control}\p{Format}\p{Nonspacing_Mark}\p{Enclosing_Mark}\p{Surrogate}]/u;

function scalarWidth(char: string): number {
  return isEastAsianWideOrFullwidth(char.codePointAt(0) ?? 0) ? 2 : 1;
}

function clusterWidth(segment: string): number {
  if (segment.length === 1 && !invisible.test(segment)) return scalarWidth(segment);
  if (/^\p{RGI_Emoji}$/v.test(segment) || /^[#*\d]\u20e3$/u.test(segment)) return 2;
  if (
    segment.includes("\u200d") &&
    (segment.match(/\p{Extended_Pictographic}/gu)?.length ?? 0) >= 2
  )
    return 2;
  // Modern Hangul L+V(+T) composes to one wide syllable.
  const visible = Array.from(segment.normalize("NFC")).filter((char) => !invisible.test(char));
  const first = visible[0];
  if (!first) return 0;
  let width = scalarWidth(first);
  for (const trailing of visible.slice(1)) {
    if (/[\p{Spacing_Mark}\uff00-\uffef\u1100-\u11ff\uac00-\ud7a3]/u.test(trailing))
      width += scalarWidth(trailing);
  }
  return width;
}

export const portableTextMetrics: TextMetrics = {
  measureWidth(text: string): number {
    if (/^[\x20-\x7e]*$/.test(text)) return text.length;
    let width = 0;
    for (const { segment } of segments.segment(text)) width += clusterWidth(segment);
    return width;
  },
};

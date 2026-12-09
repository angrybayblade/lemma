// What a node says, and how wide it is, so layout and drawing agree.

import type { Counts, ViewNode } from "./api";

/** The font of node labels. */
export const LABEL_FONT = "600 13px ui-sans-serif, system-ui, -apple-system, sans-serif";
/** The font of the line of counts under a label. */
export const SUBTITLE_FONT = "11px ui-sans-serif, system-ui, -apple-system, sans-serif";
/** The font of the eyebrow naming the open clusters a node sits in. */
export const EYEBROW_FONT = "500 10px ui-sans-serif, system-ui, -apple-system, sans-serif";

const measuring = new OffscreenCanvas(1, 1).getContext("2d");

/** How wide `text` is in the label font, or the subtitle font. */
export function measureLabel(text: string, isLabel: boolean): number {
  if (measuring === null) return text.length * 7;
  measuring.font = isLabel ? LABEL_FONT : SUBTITLE_FONT;
  return measuring.measureText(text).width;
}

/** How wide `text` is in the eyebrow font. */
export function measureEyebrow(text: string): number {
  if (measuring === null) return text.length * 6;
  measuring.font = EYEBROW_FONT;
  return measuring.measureText(text).width;
}

/** `1.2k` for 1234: counts read at a glance. */
export function compactCount(count: number): string {
  if (count < 1000) return String(count);
  if (count < 10_000) return `${(count / 1000).toFixed(1)}k`;
  return `${String(Math.round(count / 1000))}k`;
}

/** The line under a node's label: what it holds. */
export function nodeSubtitle(node: ViewNode): string {
  if (node.kind === "operation") return "operation";
  if (node.kind === "function") return "function";
  return countsLine(node.counts);
}

function countsLine(counts: Counts): string {
  const parts: string[] = [];
  if (counts.operations > 0) parts.push(`${compactCount(counts.operations)} ops`);
  if (counts.files > 0) parts.push(`${compactCount(counts.files)} files`);
  if (counts.functions > 0) parts.push(`${compactCount(counts.functions)} fns`);
  return parts.join(" · ");
}

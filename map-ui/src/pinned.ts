// The end-to-end chain through a pinned node, laid out in a line: what
// reaches it, step by step, on the left; what it reaches on the right.
// The server reads the chain from the whole workspace (`/api/chain`);
// this places it.

import type { ChainNode, ServerChain, View, ViewNode } from "./api";
import { NODE_HEIGHT, boxWidth, type PlacedNode, type Scene } from "./layout";
import { nodeSubtitle } from "./text";

/** A chain ready to place: its nodes as a view, each one's step, and where each sits. */
export interface PinnedChain {
  view: View;
  /** Negative for what reaches the pinned node, positive for what it reaches, 0 for itself. */
  steps: ReadonlyMap<string, number>;
  /** The line under each node's label: where it sits. */
  captions: ReadonlyMap<string, string>;
  /** Each node's place in the tree, for showing it there. */
  nodes: ReadonlyMap<string, ChainNode>;
}

const COLUMN_GAP = 150;
const ROW_GAP = 16;
const LEFT_OUT_PREFIX = "left-out:";
/** How many levels of a node's path its caption shows; the details panel shows them all. */
const CAPTION_LEVELS = 3;

/** The server's chain as a view, with one "N more" node at the end of each step that left nodes out. */
export function pinnedChain(chain: ServerChain): PinnedChain {
  const steps = new Map<string, number>();
  const captions = new Map<string, string>();
  const nodes: ViewNode[] = chain.nodes.map((node) => {
    steps.set(node.id, node.step);
    const view: ViewNode = { ...node, parent: null, is_open: false };
    captions.set(node.id, node.path.length > 0 ? shortPath(node.path) : nodeSubtitle(view));
    return view;
  });
  for (const { step, count } of chain.left_out) {
    const id = `${LEFT_OUT_PREFIX}${String(step)}`;
    steps.set(id, step);
    captions.set(id, "fewer connections; pin one nearer to follow it");
    nodes.push({
      id,
      parent: null,
      kind: "rest",
      label: `${String(count)} more`,
      is_open: false,
      child_count: 0,
      counts: { operations: 0, files: 0, functions: 0 },
    });
  }
  return {
    view: { nodes, relationships: chain.relationships },
    steps,
    captions,
    nodes: new Map(chain.nodes.map((node) => [node.id, node])),
  };
}

/** Lays `pinned` out in columns by step, each column centred on the pinned node. */
export function placeChain(pinned: PinnedChain): Scene {
  const byId = new Map(pinned.view.nodes.map((node) => [node.id, node]));
  const nodes: PlacedNode[] = [];
  let x = 0;
  for (const column of orderedColumns(pinned, byId)) {
    const entries = column.flatMap((id) => {
      const node = byId.get(id);
      if (node === undefined) return [];
      const caption = pinned.captions.get(id) ?? nodeSubtitle(node);
      return [{ node, caption, width: boxWidth(node.label, caption) }];
    });
    const height = entries.length * (NODE_HEIGHT + ROW_GAP) - ROW_GAP;
    let y = -height / 2;
    for (const { node, caption, width } of entries) {
      nodes.push({ node, caption, x, y, width, height: NODE_HEIGHT, depth: 0, eyebrow: [] });
      y += NODE_HEIGHT + ROW_GAP;
    }
    x += Math.max(0, ...entries.map((entry) => entry.width)) + COLUMN_GAP;
  }
  return { nodes, view: pinned.view, relationships: null, isChain: true };
}

/**
 * The chain's columns from the furthest caller to the furthest callee,
 * each ordered by where its neighbours nearer the pinned node sit, so the
 * lines between columns cross as little as they can; "N more" goes last.
 */
function orderedColumns(pinned: PinnedChain, byId: ReadonlyMap<string, ViewNode>): string[][] {
  const byStep = new Map<number, string[]>();
  for (const [id, step] of pinned.steps) {
    const column = byStep.get(step) ?? [];
    column.push(id);
    byStep.set(step, column);
  }
  const neighbours = new Map<string, string[]>();
  for (const relationship of pinned.view.relationships) {
    neighbours.set(relationship.from, [
      ...(neighbours.get(relationship.from) ?? []),
      relationship.to,
    ]);
    neighbours.set(relationship.to, [
      ...(neighbours.get(relationship.to) ?? []),
      relationship.from,
    ]);
  }
  const rows = new Map<string, number>();
  const outward = [...byStep.keys()].sort((left, right) => Math.abs(left) - Math.abs(right));
  for (const step of outward) {
    const column = byStep.get(step) ?? [];
    const inward = step - Math.sign(step);
    const weight = (id: string): number => {
      const near = (neighbours.get(id) ?? []).filter((other) => pinned.steps.get(other) === inward);
      const placed = near.map((other) => rows.get(other) ?? 0);
      return placed.length === 0 ? 0 : placed.reduce((sum, row) => sum + row, 0) / placed.length;
    };
    const isRest = (id: string): number => (byId.get(id)?.kind === "rest" ? 1 : 0);
    column.sort(
      (left, right) =>
        isRest(left) - isRest(right) || weight(left) - weight(right) || left.localeCompare(right),
    );
    column.forEach((id, row) => rows.set(id, row - (column.length - 1) / 2));
  }
  return [...byStep.keys()]
    .sort((left, right) => left - right)
    .map((step) => byStep.get(step) ?? []);
}

/** The innermost levels of a path, enough to place a node without a box as wide as the path. */
function shortPath(path: readonly string[]): string {
  const shown = path.slice(-CAPTION_LEVELS).join(" › ");
  return path.length > CAPTION_LEVELS ? `… › ${shown}` : shown;
}

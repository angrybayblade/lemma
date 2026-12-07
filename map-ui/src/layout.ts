// Placing a view as a tree that grows to the right: each depth is a
// column, and an open node's children stack in the next column, starting
// level with it. Nothing nests inside another box, so opening deeper
// levels takes new space instead of crowding the old.

import type { View, ViewNode } from "./api";
import { measureLabel, nodeSubtitle } from "./text";

/** A point on the map, in map units. */
export interface Point {
  x: number;
  y: number;
}

/** A shown node and the box it occupies. */
export interface PlacedNode {
  node: ViewNode;
  /** The line under its label: what it holds, or where it sits when the tree around it is not shown. */
  caption: string;
  x: number;
  y: number;
  width: number;
  height: number;
  /** Its column: how many open nodes it sits under. */
  depth: number;
}

/** A placed view, ready to draw. */
export interface Scene {
  nodes: PlacedNode[];
  view: View;
  /** The positions of the view's relationships to draw; `null` for all of them. */
  relationships: ReadonlySet<number> | null;
  /** Whether it is a pinned chain, whose lines are the point and so drawn brighter. */
  isChain: boolean;
}

/** A node's height: its label and the line of counts under it. */
export const NODE_HEIGHT = 46;
/** Where a node's text starts, after the dot showing its kind. */
export const TEXT_LEFT = 28;
/** The room at a node's right for the mark saying whether it opens or closes. */
export const MARK_WIDTH = 22;
const PADDING = 14;
/** The room between columns, for tree branches and the curves crossing them. */
const COLUMN_GAP = 140;
const ROW_GAP = 12;
/** The extra room between two top-level trees, so each reads as one. */
const TREE_GAP = 22;

/** Lays `view` out. */
export function placeView(view: View): Scene {
  const children = new Map<string | null, ViewNode[]>();
  for (const node of view.nodes) {
    const siblings = children.get(node.parent) ?? [];
    siblings.push(node);
    children.set(node.parent, siblings);
  }
  const depths = new Map<string, number>();
  const widths = new Map<string, number>();
  const columnWidths: number[] = [];
  for (const node of view.nodes) {
    const depth = node.parent === null ? 0 : (depths.get(node.parent) ?? 0) + 1;
    const width = boxWidth(node.label, nodeSubtitle(node));
    depths.set(node.id, depth);
    widths.set(node.id, width);
    columnWidths[depth] = Math.max(columnWidths[depth] ?? 0, width);
  }
  const measures = { children, depths, widths, columnX: columnStarts(columnWidths) };
  const nodes: PlacedNode[] = [];
  let top = 0;
  for (const root of children.get(null) ?? []) {
    top = placeTree(root, top, measures, nodes) + TREE_GAP;
  }
  return { nodes, view, relationships: null, isChain: false };
}

interface Measures {
  children: ReadonlyMap<string | null, ViewNode[]>;
  depths: ReadonlyMap<string, number>;
  widths: ReadonlyMap<string, number>;
  columnX: readonly number[];
}

/** Places `node` with its top at `top`, and its children beside it; returns the bottom of the tree. */
function placeTree(node: ViewNode, top: number, measures: Measures, into: PlacedNode[]): number {
  const depth = measures.depths.get(node.id) ?? 0;
  into.push({
    node,
    caption: nodeSubtitle(node),
    x: measures.columnX[depth] ?? 0,
    y: top,
    width: measures.widths.get(node.id) ?? 0,
    height: NODE_HEIGHT,
    depth,
  });
  let bottom = top + NODE_HEIGHT;
  let childTop = top;
  for (const child of measures.children.get(node.id) ?? []) {
    bottom = placeTree(child, childTop, measures, into);
    childTop = bottom + ROW_GAP;
  }
  return Math.max(bottom, top + NODE_HEIGHT);
}

function columnStarts(columnWidths: readonly number[]): number[] {
  const starts: number[] = [];
  let x = 0;
  for (const width of columnWidths) {
    starts.push(x);
    x += width + COLUMN_GAP;
  }
  return starts;
}

/** How wide a box must be to hold `label` above `caption`. */
export function boxWidth(label: string, caption: string): number {
  const textWidth = Math.max(measureLabel(label, true), measureLabel(caption, false));
  return Math.ceil(textWidth) + TEXT_LEFT + PADDING + MARK_WIDTH;
}

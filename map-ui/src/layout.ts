// Placing a view in layers by what uses what: callers on the left, what
// they call to the right, whatever cluster each node belongs to. An open
// cluster is not drawn: its children take its place in the order, and each
// carries an eyebrow naming the open clusters it sits in, which closes them.

import type { View, ViewNode } from "./api";
import { layerByUses } from "./layered";
import { measureEyebrow, measureLabel, nodeSubtitle } from "./text";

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
  /** Its column: its layer in the view, or its step in a chain. */
  depth: number;
  /** The open clusters it sits in, outermost first, as its eyebrow names them; empty for none. */
  eyebrow: EyebrowPart[];
}

/** One open cluster in a node's eyebrow. */
export interface EyebrowPart {
  id: string;
  label: string;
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
/** The room above a node's box for its eyebrow, which sits outside the box. */
export const EYEBROW_HEIGHT = 15;
/** Between the parts of an eyebrow. */
export const EYEBROW_SEPARATOR = " › ";
/** Where a node's text starts, after the dot showing its kind. */
export const TEXT_LEFT = 28;
/** The room at a node's right for the mark saying whether it opens or closes. */
export const MARK_WIDTH = 22;
/** How far an eyebrow starts in from its box's left edge. */
export const EYEBROW_LEFT = 4;
const PADDING = 14;
/** The room between layers, for the curves between them. */
const COLUMN_GAP = 140;
const ROW_GAP = 12;
/** The most open clusters an eyebrow names: the innermost, which say the most. */
const EYEBROW_PARTS = 3;

/** Lays `view` out. */
export function placeView(view: View): Scene {
  const parentOf = new Map(view.nodes.map((node) => [node.id, node.parent]));
  const byId = new Map(view.nodes.map((node) => [node.id, node]));
  const clustersOf = (id: string): string[] => openClustersAround(id, parentOf);
  const eyebrowOf = (id: string): EyebrowPart[] =>
    clustersOf(id)
      .slice(-EYEBROW_PARTS)
      .map((cluster) => ({ id: cluster, label: byId.get(cluster)?.label ?? cluster }));
  const shown = view.nodes.filter((node) => !node.is_open).map((node) => node.id);
  const uses = view.relationships.map((relationship) => ({
    ...relationship,
    isDeclared: relationship.kind === "links",
  }));
  const layers = layerByUses(shown, uses, clustersOf);
  const nodes = placeLayers(layers, byId, eyebrowOf);
  return { nodes, view, relationships: null, isChain: false };
}

/** The open clusters around `id`, outermost first. */
function openClustersAround(id: string, parentOf: ReadonlyMap<string, string | null>): string[] {
  const clusters: string[] = [];
  for (
    let parent = parentOf.get(id) ?? null;
    parent !== null;
    parent = parentOf.get(parent) ?? null
  ) {
    clusters.unshift(parent);
  }
  return clusters;
}

interface Entry {
  node: ViewNode;
  eyebrow: EyebrowPart[];
  y: number;
  width: number;
  height: number;
  /** How far right its eyebrow reaches from the box's left edge. */
  reach: number;
}

interface Column {
  entries: Entry[];
  width: number;
  height: number;
}

/** Each layer a column as wide as its widest node, centred on the tallest layer. */
function placeLayers(
  layers: readonly string[][],
  byId: ReadonlyMap<string, ViewNode>,
  eyebrowOf: (id: string) => EyebrowPart[],
): PlacedNode[] {
  const columns = layers.map((layer) => columnOf(layer, byId, eyebrowOf));
  const tallest = Math.max(0, ...columns.map((column) => column.height));
  const nodes: PlacedNode[] = [];
  let x = 0;
  columns.forEach((column, depth) => {
    const top = (tallest - column.height) / 2;
    for (const { node, eyebrow, y, width, height } of column.entries) {
      const caption = nodeSubtitle(node);
      nodes.push({ node, caption, x, y: top + y, width, height, depth, eyebrow });
    }
    x += column.width + COLUMN_GAP;
  });
  return nodes;
}

/** A layer's nodes stacked, each with room above it for its eyebrow. */
function columnOf(
  layer: readonly string[],
  byId: ReadonlyMap<string, ViewNode>,
  eyebrowOf: (id: string) => EyebrowPart[],
): Column {
  const entries: Entry[] = [];
  let y = 0;
  for (const id of layer) {
    const node = byId.get(id);
    if (node === undefined) continue;
    if (entries.length > 0) y += ROW_GAP;
    const eyebrow = eyebrowOf(id);
    if (eyebrow.length > 0) y += EYEBROW_HEIGHT;
    const width = boxWidth(node.label, nodeSubtitle(node));
    entries.push({ node, eyebrow, y, width, height: NODE_HEIGHT, reach: eyebrowWidth(eyebrow) });
    y += NODE_HEIGHT;
  }
  // The column also holds each eyebrow, which may be wider than its box.
  const width = Math.max(0, ...entries.map((entry) => Math.max(entry.width, entry.reach)));
  return { entries, width, height: y };
}

/** How wide `eyebrow` is, drawn from a box's left edge. */
function eyebrowWidth(eyebrow: readonly EyebrowPart[]): number {
  if (eyebrow.length === 0) return 0;
  const text = eyebrow.map((part) => part.label).join(EYEBROW_SEPARATOR);
  return Math.ceil(measureEyebrow(text)) + EYEBROW_LEFT;
}

/** How wide a box must be to hold `label` above `caption`. */
export function boxWidth(label: string, caption: string): number {
  const textWidth = Math.max(measureLabel(label, true), measureLabel(caption, false));
  return Math.ceil(textWidth) + TEXT_LEFT + PADDING + MARK_WIDTH;
}

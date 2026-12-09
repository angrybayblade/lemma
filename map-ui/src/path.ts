// What a selected node lights up: its own relationships, both ways, and the
// nodes at their other ends. Following further would run through every
// cycle (a service calling one that calls it back) and light up everything.

import type { View } from "./api";

/** What a selection lights up. */
export interface Path {
  /** The nodes lit, the selection included. */
  nodes: Set<string>;
  /** The positions, in the view's relationships, of those lit. */
  relationships: Set<number>;
}

/**
 * The relationships of `selected`, and what they connect it to. An open
 * cluster stands for everything shown inside it.
 */
export function pathThrough(view: View, selected: string): Path {
  const start = new Set([selected, ...shownInside(view, selected)]);
  const nodes = new Set(start);
  const relationships = new Set<number>();
  view.relationships.forEach((relationship, position) => {
    const isFrom = start.has(relationship.from);
    const isTo = start.has(relationship.to);
    if (!isFrom && !isTo) return;
    relationships.add(position);
    nodes.add(isFrom ? relationship.to : relationship.from);
  });
  return { nodes, relationships };
}

/** Every shown node inside the cluster `id`, at any depth. */
function shownInside(view: View, id: string): string[] {
  const inside: string[] = [];
  const parents = new Set([id]);
  for (const node of view.nodes) {
    if (node.parent === null || !parents.has(node.parent)) continue;
    inside.push(node.id);
    parents.add(node.id);
  }
  return inside;
}

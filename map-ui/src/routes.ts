// Routing relationships as smooth curves between the sides of two boxes.
// Each side spreads the ends that meet it, ordered by where their other
// ends are, so lines fan out instead of piling onto one point.

import type { ViewRelationship } from "./api";
import type { PlacedNode, Point } from "./layout";

/** A relationship drawn as one cubic curve. */
export interface Curve {
  relationship: ViewRelationship;
  /** Its position in the view's relationships. */
  position: number;
  start: Point;
  control1: Point;
  control2: Point;
  end: Point;
}

type Side = "left" | "right";

interface End {
  curve: number;
  node: PlacedNode;
  side: Side;
  /** The other end's height, which orders the ends along a side. */
  towards: number;
  isStart: boolean;
}

interface Draft {
  relationship: ViewRelationship;
  position: number;
  from: PlacedNode;
  to: PlacedNode;
  fromSide: Side;
  toSide: Side;
  start: Point;
  end: Point;
}

/** The curves of `relationships` between the boxes in `nodes`. */
export function routeRelationships(
  nodes: readonly PlacedNode[],
  relationships: readonly ViewRelationship[],
): Curve[] {
  const boxes = new Map(nodes.map((placed) => [placed.node.id, placed]));
  const drafts: Draft[] = [];
  relationships.forEach((relationship, position) => {
    const from = boxes.get(relationship.from);
    const to = boxes.get(relationship.to);
    if (from === undefined || to === undefined) return;
    const [fromSide, toSide] = sides(from, to);
    const start = { x: 0, y: 0 };
    const end = { x: 0, y: 0 };
    drafts.push({ relationship, position, from, to, fromSide, toSide, start, end });
  });
  spreadEnds(drafts);
  return drafts.map(curveOf);
}

/** Which side each end leaves from: facing each other, or both right when the boxes overlap across. */
function sides(from: PlacedNode, to: PlacedNode): [Side, Side] {
  if (from.x + from.width <= to.x) return ["right", "left"];
  if (to.x + to.width <= from.x) return ["left", "right"];
  return ["right", "right"];
}

/** Places every end along its side, spread evenly in the order of the other ends' heights. */
function spreadEnds(drafts: Draft[]): void {
  const sidesOf = new Map<string, End[]>();
  drafts.forEach((draft, curve) => {
    const ends: End[] = [
      { curve, node: draft.from, side: draft.fromSide, towards: middle(draft.to), isStart: true },
      { curve, node: draft.to, side: draft.toSide, towards: middle(draft.from), isStart: false },
    ];
    for (const end of ends) {
      const key = `${end.node.node.id}\n${end.side}`;
      const list = sidesOf.get(key) ?? [];
      list.push(end);
      sidesOf.set(key, list);
    }
  });
  for (const ends of sidesOf.values()) {
    ends.sort((left, right) => left.towards - right.towards);
    ends.forEach((end, index) => {
      const draft = drafts[end.curve];
      if (draft === undefined) return;
      const point = pointOnSide(end.node, end.side, (index + 0.5) / ends.length);
      if (end.isStart) draft.start = point;
      else draft.end = point;
    });
  }
}

/** The point `fraction` of the way down the usable part of a box's side. */
function pointOnSide(placed: PlacedNode, side: Side, fraction: number): Point {
  return {
    x: side === "right" ? placed.x + placed.width : placed.x,
    y: placed.y + 8 + (placed.height - 16) * fraction,
  };
}

function middle(placed: PlacedNode): number {
  return placed.y + placed.height / 2;
}

function curveOf(draft: Draft): Curve {
  const { start, end } = draft;
  const isLoop = draft.fromSide === draft.toSide;
  // A loop between boxes in one column only needs to clear their sides.
  const reach = isLoop
    ? Math.min(70, 22 + Math.abs(end.y - start.y) * 0.2)
    : Math.min(180, Math.max(36, Math.abs(end.x - start.x) * 0.5));
  const outward = (side: Side): number => (side === "right" ? reach : -reach);
  return {
    relationship: draft.relationship,
    position: draft.position,
    start,
    control1: { x: start.x + outward(draft.fromSide), y: start.y },
    control2: { x: end.x + outward(draft.toSide), y: end.y },
    end,
  };
}

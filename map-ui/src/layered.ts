// Ordering nodes in layers by what uses what, cluster by cluster: the
// clusters and nodes directly under one open cluster are layered by the
// uses between them, each as many layers wide as its own members need. So
// a cluster's nodes take adjacent layers, and a use between two clusters
// runs left to right, from the user to what it uses. Within a layer, the
// members of each cluster stay together, and clusters and nodes are ordered
// to keep lines between layers from crossing. Pure: the same nodes and uses
// always give the same layers.

/** How many sweeps reorder layers by where their neighbours are. */
const SWEEPS = 4;

/** One node's uses of another, `count` of them. */
export interface Use {
  from: string;
  to: string;
  count: number;
  /**
   * Whether a description declares any of them. A declared use is certain,
   * where an inferred one can be a request to another host that happens to
   * share a path, so it decides which way a cycle runs.
   */
  isDeclared: boolean;
}

/**
 * `ids` in layers, each layer top to bottom. `clustersOf` gives a node's
 * open clusters, outermost first.
 */
export function layerByUses(
  ids: readonly string[],
  uses: readonly Use[],
  clustersOf: (id: string) => readonly string[],
): string[][] {
  const order = new Map(ids.map((id, position) => [id, position]));
  const merged = mergedUses(uses, order);
  const layerOf = bandOf(ids, merged, clustersOf, 0).layerOf;
  const edges = leftToRight(merged, layerOf);
  let layers = initialLayers(ids, layerOf);
  for (let sweep = 0; sweep < SWEEPS; sweep += 1) {
    const isDown = sweep % 2 === 0;
    layers = reordered(layers, edges, isDown, clustersOf);
  }
  return layers;
}

/**
 * `uses` between known nodes, one per pair with the pair's counts added,
 * in the order each pair first comes; a node's use of itself left out.
 */
function mergedUses(uses: readonly Use[], order: ReadonlyMap<string, number>): Use[] {
  const byPair = new Map<string, Use>();
  for (const { from, to, count, isDeclared } of uses) {
    if (from === to || !order.has(from) || !order.has(to)) continue;
    const key = `${from}\u0000${to}`;
    const known = byPair.get(key);
    if (known === undefined) {
      byPair.set(key, { from, to, count, isDeclared });
      continue;
    }
    known.count += count;
    known.isDeclared ||= isDeclared;
  }
  return [...byPair.values()];
}

/**
 * `uses` as edges, without those that would close a cycle. Declared uses
 * are kept first, then the heaviest, so of two nodes that use each other,
 * the one a description says uses the other sits on the left, or else the
 * one using the other more. Mutual users then sit in successive
 * layers, not one.
 */
function acyclic(uses: readonly Use[], order: ReadonlyMap<string, number>): [string, string][] {
  const place = (id: string): number => order.get(id) ?? 0;
  const heaviestFirst = [...uses].sort(
    (left, right) =>
      Number(right.isDeclared) - Number(left.isDeclared) ||
      right.count - left.count ||
      place(left.from) - place(right.from) ||
      place(left.to) - place(right.to),
  );
  const out = new Map<string, string[]>();
  const kept: [string, string][] = [];
  for (const { from, to } of heaviestFirst) {
    if (reaches(out, to, from)) continue;
    push(out, from, to);
    kept.push([from, to]);
  }
  return kept;
}

/** Whether `target` can be reached from `start` along `out`. */
function reaches(out: ReadonlyMap<string, string[]>, start: string, target: string): boolean {
  const seen = new Set([start]);
  const stack = [start];
  for (let next = stack.pop(); next !== undefined; next = stack.pop()) {
    if (next === target) return true;
    for (const onward of out.get(next) ?? []) {
      if (seen.has(onward)) continue;
      seen.add(onward);
      stack.push(onward);
    }
  }
  return false;
}

/** The layers a cluster's nodes take, counted from its own first layer. */
interface Band {
  layerOf: Map<string, number>;
  /** How many layers it takes. */
  width: number;
}

/**
 * The band of `members`, the nodes under the open clusters they share down
 * to `level`. The units at `level` (a cluster, or a node directly under
 * the shared ones) are layered by the uses between them, each placed past
 * the furthest unit using it, and each unit's own members are banded the
 * same way inside it. `uses` are those between `members`.
 */
function bandOf(
  members: readonly string[],
  uses: readonly Use[],
  clustersOf: (id: string) => readonly string[],
  level: number,
): Band {
  const unitOf = (id: string): string => clustersOf(id)[level] ?? id;
  const membersOf = new Map<string, string[]>();
  for (const id of members) push(membersOf, unitOf(id), id);
  const usesInside = new Map<string, Use[]>();
  const usesBetween: Use[] = [];
  for (const use of uses) {
    const [from, to] = [unitOf(use.from), unitOf(use.to)];
    if (from === to) push(usesInside, from, use);
    else usesBetween.push({ ...use, from, to });
  }
  const inner = new Map<string, Band>();
  for (const [unit, inside] of membersOf) {
    // A node not in an open cluster below `level` is its own unit.
    const isNode = inside.length === 1 && inside[0] === unit;
    const band = isNode
      ? { layerOf: new Map([[unit, 0]]), width: 1 }
      : bandOf(inside, usesInside.get(unit) ?? [], clustersOf, level + 1);
    inner.set(unit, band);
  }
  const units = [...membersOf.keys()];
  const order = new Map(units.map((unit, position) => [unit, position]));
  const edges = acyclic(mergedUses(usesBetween, order), order);
  const startOf = longestPathStarts(units, edges, (unit) => inner.get(unit)?.width ?? 1);
  const layerOf = new Map<string, number>();
  let width = 0;
  for (const [unit, band] of inner) {
    const start = startOf.get(unit) ?? 0;
    for (const [id, layer] of band.layerOf) layerOf.set(id, start + layer);
    width = Math.max(width, start + band.width);
  }
  return { layerOf, width };
}

/**
 * Each unit's first layer: 0 for one nothing uses, otherwise just past the
 * furthest end of the units that use it, each `widthOf` layers wide.
 */
function longestPathStarts(
  ids: readonly string[],
  edges: readonly [string, string][],
  widthOf: (id: string) => number,
): Map<string, number> {
  const out = new Map<string, string[]>();
  const waiting = new Map<string, number>(ids.map((id) => [id, 0]));
  for (const [from, to] of edges) {
    push(out, from, to);
    waiting.set(to, (waiting.get(to) ?? 0) + 1);
  }
  const startOf = new Map<string, number>(ids.map((id) => [id, 0]));
  const ready = ids.filter((id) => waiting.get(id) === 0);
  for (let next = ready.shift(); next !== undefined; next = ready.shift()) {
    const end = (startOf.get(next) ?? 0) + widthOf(next);
    for (const target of out.get(next) ?? []) {
      startOf.set(target, Math.max(startOf.get(target) ?? 0, end));
      const left = (waiting.get(target) ?? 1) - 1;
      waiting.set(target, left);
      if (left === 0) ready.push(target);
    }
  }
  return startOf;
}

/**
 * `uses` turned to run from the earlier layer to the later, for ordering
 * within layers; a use that goes back, closing a cycle, counts the same.
 */
function leftToRight(
  uses: readonly Use[],
  layerOf: ReadonlyMap<string, number>,
): [string, string][] {
  const edges: [string, string][] = [];
  for (const { from, to } of uses) {
    const [fromLayer, toLayer] = [layerOf.get(from) ?? 0, layerOf.get(to) ?? 0];
    if (fromLayer < toLayer) edges.push([from, to]);
    if (toLayer < fromLayer) edges.push([to, from]);
  }
  return edges;
}

function push<Value>(map: Map<string, Value[]>, key: string, value: Value): void {
  const values = map.get(key);
  if (values === undefined) map.set(key, [value]);
  else values.push(value);
}

function initialLayers(ids: readonly string[], layerOf: ReadonlyMap<string, number>): string[][] {
  const layers: string[][] = [];
  for (const id of ids) {
    const layer = layerOf.get(id) ?? 0;
    while (layers.length <= layer) layers.push([]);
    layers[layer]?.push(id);
  }
  return layers;
}

/**
 * Each layer reordered by the mean position of its neighbours in the
 * layers already placed this sweep: those before it going down, after it
 * going up. A node with no such neighbour keeps its place.
 */
function reordered(
  layers: readonly string[][],
  edges: readonly [string, string][],
  isDown: boolean,
  clustersOf: (id: string) => readonly string[],
): string[][] {
  const neighbours = new Map<string, string[]>();
  for (const [from, to] of edges) {
    const [near, far] = isDown ? [to, from] : [from, to];
    neighbours.set(near, [...(neighbours.get(near) ?? []), far]);
  }
  const result = layers.map((layer) => [...layer]);
  const position = new Map<string, number>();
  const indices = layers.map((_, index) => index);
  if (!isDown) indices.reverse();
  for (const index of indices) {
    const layer = result[index] ?? [];
    const key = new Map<string, number>();
    layer.forEach((id, place) => {
      const placed = (neighbours.get(id) ?? []).flatMap((other) => {
        const at = position.get(other);
        return at === undefined ? [] : [at];
      });
      key.set(id, placed.length === 0 ? place : mean(placed));
    });
    const arranged = keepingClustersTogether(layer, key, clustersOf, 0);
    result[index] = arranged;
    arranged.forEach((id, place) => position.set(id, place));
  }
  return result;
}

/**
 * `ids` ordered by `key`, the members of each cluster kept together: at
 * each level a cluster counts as one entry, placed by its members' mean
 * key, and its members are ordered the same way inside it.
 */
function keepingClustersTogether(
  ids: readonly string[],
  key: ReadonlyMap<string, number>,
  clustersOf: (id: string) => readonly string[],
  level: number,
): string[] {
  const groups = new Map<string, string[]>();
  for (const id of ids) {
    const group = clustersOf(id)[level] ?? id;
    groups.set(group, [...(groups.get(group) ?? []), id]);
  }
  const entries = [...groups].map(([group, members]) => {
    const isCluster = members.some((member) => clustersOf(member)[level] === group);
    const ordered = isCluster
      ? keepingClustersTogether(members, key, clustersOf, level + 1)
      : members;
    const score = mean(members.map((member) => key.get(member) ?? 0));
    return { group, ordered, score };
  });
  entries.sort((left, right) => left.score - right.score || left.group.localeCompare(right.group));
  return entries.flatMap((entry) => entry.ordered);
}

function mean(values: readonly number[]): number {
  return values.reduce((sum, value) => sum + value, 0) / Math.max(1, values.length);
}

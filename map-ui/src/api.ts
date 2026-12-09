// The view `lemma map` serves, as `lemma_map::View` serializes it.

/** What a node stands for. */
export type NodeKind =
  | "workspace"
  | "repository"
  | "service"
  | "operations"
  | "path_group"
  | "operation"
  | "directory"
  | "file"
  | "function"
  /** The children of an open cluster that are not shown; opening it shows them all. */
  | "rest";

/** How the contents of two shown nodes are related. */
/**
 * `calls` is a request inference matched to an operation by method and path,
 * which a request to another host can match by mistake; `links` is a call a
 * description's link declares.
 * `calls_function` is matched by name: approximate, as two functions can share a name.
 * `calls_exactly` is what a language server reported, only in pinned chains.
 */
export type RelationshipKind =
  "imports" | "calls" | "links" | "handled_by" | "calls_function" | "calls_exactly";

/** How many operations, files and functions a node holds. */
export interface Counts {
  operations: number;
  files: number;
  functions: number;
}

/** A node shown: a cluster that can be opened, or a leaf. */
export interface ViewNode {
  id: string;
  /** The open cluster it is shown in; `null` at the top. */
  parent: string | null;
  kind: NodeKind;
  label: string;
  is_open: boolean;
  child_count: number;
  counts: Counts;
}

/** Relationships of one kind between what two shown nodes hold, counted. */
export interface ViewRelationship {
  from: string;
  to: string;
  kind: RelationshipKind;
  count: number;
}

/** What shows for one set of open clusters. */
export interface View {
  nodes: ViewNode[];
  relationships: ViewRelationship[];
}

/** Asks the server for the view with the clusters in `open` open. */
export async function fetchView(open: ReadonlySet<string>): Promise<View> {
  return (await post("/api/view", { open: [...open] })) as View;
}

/** A node found by a search. */
export interface SearchHit {
  id: string;
  kind: NodeKind;
  label: string;
  /** The labels of the nodes above it, outermost first. */
  path: string[];
  /** The ids of the nodes above it, outermost first: what to open to show it. */
  ancestors: string[];
}

/** One node of the chain through a pinned node. */
export interface ChainNode {
  id: string;
  kind: NodeKind;
  label: string;
  path: string[];
  ancestors: string[];
  /** Negative for what reaches the pinned node, positive for what it reaches, 0 for itself. */
  step: number;
  counts: Counts;
  child_count: number;
}

/** The end-to-end chain through a pinned node, as the server reads it from the whole workspace. */
export interface ServerChain {
  nodes: ChainNode[];
  relationships: ViewRelationship[];
  /** For each step that kept fewer nodes than it reached, how many it left out. */
  left_out: { step: number; count: number }[];
  /** Whether calls between functions near the pinned node came from a language server. */
  is_exact: boolean;
}

/** Finds nodes whose names match `query`, best first. */
export async function searchNodes(query: string): Promise<SearchHit[]> {
  return (await post("/api/search", { query, limit: 12 })) as SearchHit[];
}

/**
 * Where a chain comes from: the map's own facts (instant), or `lemma graph`
 * across the workspace, by name or from the language servers. The graph
 * answers only for a function or an operation with a handler, and its
 * first answer can take half a minute while the daemon reads the system.
 */
export type ChainSource = "map" | "names" | "exact";

/** Asks for the chain through the node `id`, from `source`. */
export async function fetchChain(id: string, source: ChainSource = "map"): Promise<ServerChain> {
  return (await post("/api/chain", { id, source })) as ServerChain;
}

async function post(path: string, body: unknown): Promise<unknown> {
  const response = await fetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!response.ok) {
    const said = await response.text();
    throw new Error(said === "" ? `the map server answered ${String(response.status)}` : said);
  }
  return response.json();
}

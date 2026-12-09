# The workspace map

**Status: experimental, 2026-12-06.** `lemma map` serves a workspace to a browser as a map people can explore: its repositories, services, operations and code as clusters to open, the relationships between whatever is open, a search over every name, and the chain through a pinned node. It is built on the facts `lemma verify` reads, and the chain on `lemma graph`.

## Problem

Lemma's answers are written for agents: a finding, a list of references, a tree in a terminal. A person joining a system, reviewing a change or tracing a request across repositories needs to see the system first and the code second: which repositories call which, what a service offers, how one function reaches another service's handler. Generated documentation goes stale, and an assistant's prose cannot be checked. The facts Lemma already holds can be shown directly, with every line on the map standing for relationships Lemma read.

## Goal

A page that starts at the repositories and opens, a level at a time, down to functions; that draws the relationships between what is shown at whatever level, counted; that finds any name as it is typed; and that shows, for any node, the chain of what reaches it and what it reaches, end to end across repositories.

## Decisions

- **The map is a view of facts, not a second analysis.** The tree and its relationships come from one `lemma verify` run (relations `operation`, `route`, `in_file`, `imports`, `calls_function`, `named`, the inferred and declared links, and declared operations). Nothing on the map is inferred by the map beyond grouping and counting, except calls between functions matched by name, which are drawn apart as approximate.
- **A pure model.** `lemma-map` builds the tree and answers views, searches and chains from facts alone, with no I/O. The command, `lemma map`, reads the facts and serves the model over HTTP (`tiny_http`, on `127.0.0.1` only). The page holds no model of its own: it lays out and draws what the server answers. A native client can reuse the model unchanged.
- **Web first.** Measured on a ten-repository workspace (209,762 nodes), a view is answered in under 60 ms, a search in about 20 ms and a chain in under 2 ms; drawing took under 50 ms in a browser without a GPU. No step was bound by the browser, so the page stays a web page, which can also be linked to and, later, exported. A native client stays possible for live updates; see [open questions](#open-questions).
- **Layers by use, clusters named in eyebrows (2026-12-07).** Shown nodes are laid out in layers by what uses what, callers left of what they call, whatever kind each node is, cluster by cluster: the clusters and nodes directly under one open cluster (or at the top) are layered by the uses between them (longest path from those nothing uses), each as many layers wide as its own members need. So an open cluster's nodes take adjacent layers and a use between two clusters runs left to right. Layering all shown nodes as one graph put a cluster's members nothing used, such as operations no shown code calls, in the first layer beside the repositories calling its other operations, and spread one repository over the whole width. Of uses that would close a cycle, declared ones are kept first, then the heaviest, so of two that use each other, the one a description's link says calls the other sits on the left, or else the one using the other more. Declared calls are their own kind (`links`, drawn "calls (declared)") for this: inference matches a request to an operation by method and path alone, so a repository's requests to other hosts (`GET /api`, `/openapi.json`) can outnumber, as false calls, the few calls its description declares the other way. An open cluster is not drawn: its children join the one order, each with an eyebrow above its box, outside it, naming the open clusters it sits in, innermost three, and clicking a part closes that cluster. Within a layer a cluster's members stay together and layers are reordered by where their neighbours are, to keep lines from crossing. The first layout gave each tree level a column, joined by branches; it read as a filing tree, so repositories sat in one column whatever called what. Hulls around an open cluster's members came next and were dropped: a cluster's members spread over several layers, so hulls overlapped other clusters' nodes and each other, and their chips collided.
- **Bounded clusters.** An open cluster shows its 24 most connected children and gathers the rest into one node that opens to show them all; a chain keeps 16 nodes of each step and says how many it left out. Past those numbers a picture stops being readable.
- **Relationships combine upward.** Every relationship between two leaves is drawn between the nearest shown node at each end, counted; one inside a single shown node is left out.
- **Declared operations are on the map.** An operation a description declares by name (a function another service invokes) sits under its service, handled by its implementation, and a declared link is a call from the client's implementation: code-only links are as visible as HTTP ones.

## Interaction

Click selects a node and lights up its own relationships; double-click opens or closes it; right-click opens its menu (pin, open or close, show in the tree, copy its id). `/` focuses the search. Two-finger scroll pans; pinch, ⌘-scroll or a mouse wheel zooms. The open nodes and the pinned one are kept in the page's address.

## Chains

A pinned node is shown with only its chain, in a line: what reaches it, step by step, on the left, and what it reaches on the right, each node captioned with where it sits. The chain is told at the pinned node's grain: repositories for a repository, services for a service, functions, files and operations for anything finer. Calls to operations, their handlers and calls between functions are followed; imports are not, as nearly every file reaches most others through them.

The first chains were walked by the map from its own facts, and asked language servers for exact calls around a pinned function. That walk stopped where `lemma graph` does not: at calls made through a value (`calls_function` records only calls named directly), at routes registered by a constructor, and at the edge of the pinned symbol's repository. `lemma graph` is Lemma's answer to what connects to a symbol, and since it follows uses across a workspace both ways and through declared links ([spec 14, entry 9](14-sentry.md)), the chain of a function is now `lemma graph`'s:

- **Two answers, the second replacing the first.** The map's own chain, at once; then `lemma graph --workspace --source lsp`, or `--source names` when the servers cannot answer. Exact comes first because it is the faster once warm: on the six-repository workspace 3.5 s, where names took 23 s, as it reads every body of the repository on each ask. Both run as this binary in the workspace, so they go through the daemon, which keeps the traced system between pins; the first after the daemon starts takes about a minute.
- **An operation is pinned through its handler.** Its graph is its handler's, rooted at the operation, so what reaches it is what calls the operation and what it reaches is what its handler does.
- **The map's names.** Graph nodes land on the map's: operations by service and name (a declared one by its address's last part), code by repository, file and qualified name. A definition the map does not hold stands as its file; one in a file the map does not hold is left out. A use found through a method's type is drawn as a call by name: a Go route registered with its handler type's constructor reaches the handler only that way.
- **Which 16 a step keeps.** Ranking by connections to the step before failed in a fan-in: the climb from a function service's handler reached a shared helper with dozens of callers, all tied at one, and id order kept 16 routes eight calls away over the route one call away and its callers in the SDKs and the dashboard. A step now keeps first the nodes fewest uses from a crossing into another repository (a node reached from another repository is one), taking one of each repository before a second of any, then code inside a service over code outside every service, then the most connected. Each rule is general, not tuned to the case that showed the need: a chain across services is read for its crossings, every repository it reaches should show, and examples matter less than the code they exercise.
- **The map keeps** the steps, the bound on each, and the drawing (`lemma_map::chain_of_uses`, pure). Repositories, services, directories and files are still chained from the map's facts, as `lemma graph` starts only from a symbol.

## What landed

- `crates/lemma-map`: the tree, views, search, chains from the map's facts, and chains from a graph of uses.
- `lemma map`, with `/api/view`, `/api/search` and `/api/chain` (`source`: `map`, `names` or `exact`), and requests answered on their own threads, since a graph can take seconds.
- `map-ui/`: TypeScript, PixiJS for drawing, built to the two files `lemma map` embeds (`crates/lemma-cli/assets/map/`).
- `lemma verify --json` lists declared operations (`declared_operations`), which the map reads.

## Open questions

- **Chains of clusters on `lemma graph`.** A repository or service is still chained from the map's facts; grouping its contents' graphs would make every chain one answer.
- **A static export.** The same views as files a CI job can publish and a change can link to, for the documentation the map was first proposed as.
- **Live updates.** Following sentry's journal so the map changes as the code does; the case for a native client rests here and on how the page feels on real hardware.
- **Built files in the repository.** The page's built script is committed so `cargo build` needs no JavaScript toolchain; a build step in CI would keep it out.

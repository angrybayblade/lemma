// The page: keeps which nodes are open, which is selected and which is
// pinned, asks for the view (or the chain through the pinned node), lays
// it out and draws it, and describes the selection.

import { fetchChain, fetchView, type View, type ViewNode } from "./api";
import { placeView } from "./layout";
import { ContextMenu, type MenuItem } from "./menu";
import { pathThrough } from "./path";
import { pinnedChain, placeChain, type PinnedChain } from "./pinned";
import { MapRenderer } from "./render";
import { SearchBox } from "./search";
import { compactCount, nodeSubtitle } from "./text";

// The open nodes and the pinned one are kept in the address, so a view can be linked to.
const address = new URLSearchParams(location.hash.slice(1));
const open = new Set<string>(listed(address.get("open")));
let pinned: string | null = address.get("pin");
let chain: PinnedChain | null = null;
let selected: string | null = null;
let current: View = { nodes: [], relationships: [] };
let asked = 0;

const status = element("status");
const details = element("details");
const pinChip = element("pinned");
const pinLabel = element("pinned-label");
const notice = element("notice");
const menu = new ContextMenu();
const search = new SearchBox(element("search") as HTMLInputElement, element("hits"), (hit) => {
  void pin(hit.id);
});

const renderer = new MapRenderer(element("map"), {
  select: (id) => {
    selected = id;
    showSelection();
  },
  open: (id) => {
    if (chain !== null) void pin(id);
    else openNode(id);
  },
  close: (id) => {
    if (chain !== null) void pin(id);
    else closeNode(id);
  },
  menu: (node, at) => {
    menu.show(node.label, menuItems(node), at.x, at.y);
  },
});

/** What is drawn: the chain while pinned, otherwise the tree's view. */
function shown(): View {
  return chain?.view ?? current;
}

function openNode(id: string): void {
  open.add(id);
  // An open node's connections are everything under it: selecting it would light up all.
  selected = null;
  void show(id, true);
}

function closeNode(id: string): void {
  open.delete(id);
  open.delete(`${id}+rest`);
  selected = id;
  void show(id, false);
}

/** Shows the end-to-end chain through `id`, as the server reads it from the whole workspace. */
async function pin(id: string): Promise<void> {
  if (id.startsWith("left-out:")) return;
  const ask = ++asked;
  status.textContent = "following its chain…";
  try {
    const found = pinnedChain(await fetchChain(id));
    if (ask !== asked) return;
    pinned = id;
    chain = found;
    // The whole chain stays lit; selecting the pinned node would dim all but its neighbours.
    selected = null;
    redraw(null);
    renderer.fitAround(id);
    if (chain.nodes.get(id)?.kind === "function") void makeExact(id, ask);
  } catch (error) {
    status.textContent = error instanceof Error ? error.message : String(error);
  }
}

/**
 * Asks for the chain through `id` again, with calls near it from the
 * language servers, and slides into it; unless something else was asked
 * meanwhile (`ask` no longer the latest).
 */
async function makeExact(id: string, ask: number): Promise<void> {
  const name = chain?.nodes.get(id)?.label ?? id;
  const byName = chain?.nodes.size ?? 0;
  status.textContent = `${status.textContent} · asking language servers…`;
  say(
    byName <= 1
      ? `No calls to or from ${name} matched by name. Asking the language servers; the first answer can take half a minute while they start.`
      : `Asking the language servers which calls near ${name} are exact…`,
  );
  renderer.pulse(id);
  try {
    const found = pinnedChain(await fetchChain(id, true));
    if (ask !== asked || pinned !== id) return;
    chain = found;
    redraw(id);
    status.textContent = `${String(found.nodes.size)} on its chain · calls near it exact`;
    say(
      found.nodes.size <= 1
        ? `The language servers found nothing that calls ${name} or that it calls.`
        : null,
    );
  } catch (error) {
    if (ask !== asked || pinned !== id) return;
    renderer.pulse(null);
    const reason = error instanceof Error ? error.message : String(error);
    status.textContent = `${String(byName)} on its chain · by name`;
    say(
      byName <= 1
        ? `Nothing calls ${name} or is called by it by name, and the language servers could not answer: ${reason}`
        : `Calls stay matched by name; the language servers could not answer: ${reason}`,
    );
  }
}

/** Shows `message` over the map, or hides the notice for `null`. */
function say(message: string | null): void {
  notice.hidden = message === null;
  notice.textContent = message ?? "";
}

/** Goes back to the tree, opening what holds `id` so it shows, and framing it. */
function unpin(id: string | null): void {
  const node = id === null ? undefined : chain?.nodes.get(id);
  for (const ancestor of node?.ancestors ?? []) open.add(ancestor);
  pinned = null;
  chain = null;
  selected = node === undefined ? null : node.id;
  void show(selected, selected !== null);
}

function menuItems(node: ViewNode): MenuItem[] {
  if (node.id.startsWith("left-out:")) return [];
  const items: MenuItem[] = [];
  if (pinned === node.id) {
    items.push({
      label: "Unpin",
      hint: "Esc",
      run: () => {
        unpin(node.id);
      },
    });
  } else {
    items.push({ label: "Pin end-to-end view", run: () => void pin(node.id) });
  }
  if (chain !== null) {
    items.push({
      label: "Show in tree",
      run: () => {
        unpin(node.id);
      },
    });
  } else if (node.is_open) {
    items.push({
      label: "Close",
      run: () => {
        closeNode(node.id);
      },
    });
  } else if (node.child_count > 0) {
    const label = node.kind === "rest" ? "Show all" : "Open";
    items.push({
      label,
      run: () => {
        openNode(node.id);
      },
    });
  }
  items.push({
    label: "Highlight connections",
    run: () => {
      selected = node.id;
      showSelection();
    },
  });
  items.push({ label: "Copy id", run: () => void navigator.clipboard.writeText(node.id) });
  return items;
}

/** Asks for the view of the open nodes and draws it, keeping `anchor` in place, and framing it when `frames`. */
async function show(anchor: string | null, frames: boolean): Promise<void> {
  const ask = ++asked;
  status.textContent = "loading…";
  try {
    const view = await fetchView(open);
    if (ask !== asked) return;
    current = view;
    redraw(frames ? null : anchor);
    if (frames && anchor !== null) renderer.frame(anchor);
  } catch (error) {
    status.textContent = error instanceof Error ? error.message : String(error);
  }
}

/** Draws what is current again: the pinned chain, or the tree. */
function redraw(anchor: string | null): void {
  say(null);
  renderer.pulse(null);
  if (selected !== null && !shown().nodes.some((node) => node.id === selected)) selected = null;
  writeAddress();
  if (chain === null) {
    renderer.draw(placeView(current), anchor);
    pinChip.hidden = true;
    status.textContent = `${String(current.nodes.length)} shown`;
  } else {
    renderer.draw(placeChain(chain), anchor);
    pinChip.hidden = false;
    pinLabel.textContent = chain.nodes.get(pinned ?? "")?.label ?? pinned ?? "";
    status.textContent = `${String(chain.nodes.size)} on its chain`;
  }
  showSelection();
}

/** Lights up the selected node's connections and describes it. */
function showSelection(): void {
  const view = shown();
  const node = view.nodes.find((candidate) => candidate.id === selected);
  if (node === undefined) {
    renderer.highlight(null, chain === null ? null : pinned);
    details.hidden = true;
    return;
  }
  const path = pathThrough(view, node.id);
  renderer.highlight(path, node.id);
  describe(view, node, path.nodes.size - 1);
}

function describe(view: View, node: ViewNode, connected: number): void {
  const path = chain?.nodes.get(node.id)?.path;
  const where = path === undefined || path.length === 0 ? undefined : path.join(" › ");
  const lines = [
    `<strong>${escape(node.label)}</strong> <span class="muted">${words(node.kind)}</span>`,
  ];
  if (where !== undefined) lines.push(`<span class="muted">${escape(where)}</span>`);
  const subtitle = nodeSubtitle(node);
  if (subtitle !== "") lines.push(escape(subtitle));
  for (const relationship of view.relationships) {
    const count = `<span class="muted">×${compactCount(relationship.count)}</span>`;
    if (relationship.from === node.id) {
      lines.push(`→ ${words(relationship.kind)} ${label(view, relationship.to)} ${count}`);
    } else if (relationship.to === node.id) {
      lines.push(`← ${label(view, relationship.from)} ${words(relationship.kind)} it ${count}`);
    }
  }
  lines.push(`<span class="muted">${String(connected)} connected · right-click for more</span>`);
  details.innerHTML = lines.join("<br>");
  details.hidden = false;
}

function words(name: string): string {
  if (name === "calls_function") return "calls (by name)";
  if (name === "calls_exactly") return "calls (exact)";
  return name.replace("_", " ");
}

function label(view: View, id: string): string {
  return escape(view.nodes.find((node) => node.id === id)?.label ?? id);
}

function escape(text: string): string {
  return text.replace(/[&<>"]/g, (character) => `&#${String(character.charCodeAt(0))};`);
}

function element(id: string): HTMLElement {
  const found = document.getElementById(id);
  if (found === null) throw new Error(`the page has no #${id}`);
  return found;
}

function listed(value: string | null): string[] {
  return value === null || value === "" ? [] : value.split("|");
}

function writeAddress(): void {
  const parameters = new URLSearchParams();
  if (open.size > 0) parameters.set("open", [...open].sort().join("|"));
  if (pinned !== null && chain !== null) parameters.set("pin", pinned);
  const hash = parameters.toString();
  history.replaceState(null, "", hash === "" ? " " : `#${hash}`);
}

element("fit").addEventListener("click", () => {
  renderer.fit();
});
element("collapse").addEventListener("click", () => {
  open.clear();
  pinned = null;
  chain = null;
  selected = null;
  void show(null, false).then(() => {
    renderer.fit();
  });
});
element("unpin").addEventListener("click", () => {
  unpin(pinned);
});
window.addEventListener("keydown", (event) => {
  if (search.isFocused) return;
  if (event.key === "Escape") {
    if (menu.isShowing) menu.hide();
    else if (selected !== null && selected !== pinned) {
      selected = null;
      showSelection();
    } else if (chain !== null) unpin(pinned);
    else {
      selected = null;
      showSelection();
    }
  }
  if (event.key === "f") renderer.fit();
  if (event.key === "=" || event.key === "+") renderer.zoomBy(1.4);
  if (event.key === "-") renderer.zoomBy(1 / 1.4);
});

await renderer.start();
await show(null, false);
if (pinned !== null) await pin(pinned);

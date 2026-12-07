// The search box: matches appear as you type, arrow keys move through
// them, Enter or a click picks one. `/` or ⌘K focuses it from anywhere.

import { searchNodes, type SearchHit } from "./api";

/** How long typing must pause before a search is sent. */
const PAUSE_MS = 70;

/** Shows live matches for what is typed into `input`, in `list`, and calls `pick` with the one chosen. */
export class SearchBox {
  private hits: SearchHit[] = [];
  private active = 0;
  private asked = 0;
  private timer: number | undefined;

  constructor(
    private readonly input: HTMLInputElement,
    private readonly list: HTMLElement,
    private readonly pick: (hit: SearchHit) => void,
  ) {
    input.addEventListener("input", () => {
      window.clearTimeout(this.timer);
      this.timer = window.setTimeout(() => void this.search(), PAUSE_MS);
    });
    input.addEventListener("keydown", (event) => {
      this.onKey(event);
    });
    input.addEventListener("blur", () => {
      window.setTimeout(() => {
        this.list.hidden = true;
      }, 120);
    });
    input.addEventListener("focus", () => {
      if (this.hits.length > 0) this.list.hidden = false;
    });
    window.addEventListener("keydown", (event) => {
      const wantsSearch =
        event.key === "/" || (event.key === "k" && (event.metaKey || event.ctrlKey));
      if (!wantsSearch || document.activeElement === input) return;
      event.preventDefault();
      input.focus();
      input.select();
    });
  }

  /** Whether the box has the keyboard, so other shortcuts stay out of its way. */
  get isFocused(): boolean {
    return document.activeElement === this.input;
  }

  private async search(): Promise<void> {
    const ask = ++this.asked;
    const query = this.input.value;
    const hits = query.trim() === "" ? [] : await searchNodes(query);
    if (ask !== this.asked) return;
    this.hits = hits;
    this.active = 0;
    this.render();
  }

  private onKey(event: KeyboardEvent): void {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const step = event.key === "ArrowDown" ? 1 : -1;
      this.active = (this.active + step + this.hits.length) % Math.max(1, this.hits.length);
      this.render();
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      this.choose(this.hits[this.active]);
      return;
    }
    if (event.key === "Escape") {
      event.stopPropagation();
      this.list.hidden = true;
      this.input.blur();
    }
  }

  private choose(hit: SearchHit | undefined): void {
    if (hit === undefined) return;
    this.list.hidden = true;
    this.input.blur();
    this.pick(hit);
  }

  private render(): void {
    this.list.replaceChildren(
      ...this.hits.map((hit, index) => {
        const row = document.createElement("button");
        row.type = "button";
        row.className = index === this.active ? "hit active" : "hit";
        const label = document.createElement("span");
        label.className = `hit-label kind-${hit.kind}`;
        label.textContent = hit.label;
        const where = document.createElement("span");
        where.className = "hit-path";
        where.textContent = [...hit.path, hit.kind.replace("_", " ")].join(" › ");
        row.append(label, where);
        row.addEventListener("mousedown", (event) => {
          event.preventDefault();
          this.choose(hit);
        });
        return row;
      }),
    );
    if (this.hits.length === 0 && this.input.value.trim() !== "") {
      const empty = document.createElement("div");
      empty.className = "hit-path empty";
      empty.textContent = "nothing matches";
      this.list.append(empty);
    }
    this.list.hidden = this.input.value.trim() === "";
  }
}

// A node's context menu: a short list of actions shown where the pointer
// right-clicked, gone on the next click, Escape, scroll or choice.

/** One action in the menu. */
export interface MenuItem {
  label: string;
  /** A key that does the same, shown at the right. */
  hint?: string;
  run: () => void;
}

/** The menu, kept in one element and reused. */
export class ContextMenu {
  private readonly element = document.createElement("div");

  constructor() {
    this.element.className = "menu";
    this.element.hidden = true;
    this.element.setAttribute("role", "menu");
    document.body.appendChild(this.element);
    const hide = (): void => {
      this.hide();
    };
    window.addEventListener("pointerdown", (event) => {
      if (!this.element.contains(event.target as Node)) hide();
    });
    window.addEventListener("wheel", hide, { passive: true });
    window.addEventListener("blur", hide);
  }

  /** Whether the menu is showing. */
  get isShowing(): boolean {
    return !this.element.hidden;
  }

  /** Shows `items` under `title` at the screen point (`x`, `y`), kept inside the window. */
  show(title: string, items: readonly MenuItem[], x: number, y: number): void {
    this.element.replaceChildren(heading(title), ...items.map((item) => this.button(item)));
    this.element.hidden = false;
    const { width, height } = this.element.getBoundingClientRect();
    this.element.style.left = `${String(Math.min(x, window.innerWidth - width - 8))}px`;
    this.element.style.top = `${String(Math.min(y, window.innerHeight - height - 8))}px`;
    this.element.querySelector("button")?.focus();
  }

  /** Hides the menu. */
  hide(): void {
    this.element.hidden = true;
  }

  private button(item: MenuItem): HTMLButtonElement {
    const button = document.createElement("button");
    button.type = "button";
    button.setAttribute("role", "menuitem");
    button.append(item.label);
    if (item.hint !== undefined) {
      const hint = document.createElement("span");
      hint.className = "hint";
      hint.textContent = item.hint;
      button.append(hint);
    }
    button.addEventListener("click", () => {
      this.hide();
      item.run();
    });
    return button;
  }
}

function heading(title: string): HTMLElement {
  const element = document.createElement("div");
  element.className = "menu-title";
  element.textContent = title;
  return element;
}

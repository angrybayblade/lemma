// Drawing a scene with WebGL: relationships under boxes, on a faint dot
// grid that moves with the map. A box whose clusters are open names them
// in an eyebrow above its box; clicking a part closes that cluster.
//
// Click selects a node and lights up its relationships; double-click opens
// it and frames it. Two-finger scroll pans; pinch, ⌘-scroll or a mouse
// wheel zooms toward the pointer. Changes of emphasis fade rather than snap.

import {
  Application,
  Container,
  Graphics,
  Text,
  Texture,
  TilingSprite,
  type TextStyleOptions,
} from "pixi.js";

import type { NodeKind, RelationshipKind, ViewNode } from "./api";
import {
  EYEBROW_HEIGHT,
  EYEBROW_LEFT,
  EYEBROW_SEPARATOR,
  MARK_WIDTH,
  TEXT_LEFT,
  type EyebrowPart,
  type PlacedNode,
  type Point,
  type Scene,
} from "./layout";
import type { Path } from "./path";
import { routeRelationships, type Curve } from "./routes";

/** What the page is told about clicks. */
export interface MapEvents {
  /** A node was clicked, or the background (`null`). */
  select(id: string | null): void;
  /** A closed node with children was double-clicked. */
  open(id: string): void;
  /** An open node was double-clicked. */
  close(id: string): void;
  /** A node was right-clicked, at this point of the window. */
  menu(node: ViewNode, at: Point): void;
}

const BACKGROUND = 0x0b0d10;
const GRID_DOT = 0x1c2027;
const GRID_SPACING = 28;
const BOX_FILL = 0x13161b;
const BOX_STROKE = 0x262b33;
const BOX_STROKE_OPENABLE = 0x39404b;
const HOVER_STROKE = 0x5a6372;
const OPEN_FILL = 0x181c23;
const OPEN_STROKE = 0x4a5260;
const SELECTED_STROKE = 0xe8ebf0;
const FONT_FAMILY = "ui-sans-serif, system-ui, -apple-system, sans-serif";
const DRAG_THRESHOLD = 4;
const CAMERA_MS = 360;
const MOVE_MS = 280;
/** How much of the remaining way a fading alpha goes each frame. */
const FADE_RATE = 0.22;
const RESTING_ROUTE_ALPHA = 0.4;
const RESTING_CHAIN_ALPHA = 0.8;
/** The smallest zoom a pinned chain opens at, so its boxes stay readable. */
const READABLE_SCALE = 0.75;
/** Below this zoom, counts are hidden: they are unreadable and only add noise. */
const SUBTITLE_MIN_SCALE = 0.6;

const KIND_COLORS: Record<NodeKind, number> = {
  workspace: 0x8a94a6,
  repository: 0xd9925c,
  service: 0x56b8ad,
  operations: 0xa892e3,
  path_group: 0xa892e3,
  operation: 0xa892e3,
  directory: 0x7f8b9c,
  file: 0x9aa6b8,
  function: 0xc2cad6,
  rest: 0x4b5361,
};

const RELATIONSHIP_COLORS: Record<RelationshipKind, number> = {
  calls: 0xe9a65c,
  links: 0xf2d06b,
  imports: 0x7096d4,
  handled_by: 0x7cc68d,
  calls_function: 0x5b8796,
  calls_exactly: 0x5fe0cf,
};

const LABEL_STYLE: TextStyleOptions = {
  fontFamily: FONT_FAMILY,
  fontSize: 13,
  fontWeight: "600",
  fill: 0xe3e6eb,
};
const MARK_STYLE: TextStyleOptions = { fontFamily: FONT_FAMILY, fontSize: 15, fill: 0x6f7889 };
const SUBTITLE_STYLE: TextStyleOptions = { fontFamily: FONT_FAMILY, fontSize: 11, fill: 0x737c8d };
const EYEBROW_COLOR = 0x6f7889;
const EYEBROW_HOVER = 0xc9ced6;
const EYEBROW_STYLE: TextStyleOptions = {
  fontFamily: FONT_FAMILY,
  fontSize: 10,
  fontWeight: "500",
  fill: EYEBROW_COLOR,
};
/** Where an eyebrow's text starts, above its box's top. */
const EYEBROW_TOP = -EYEBROW_HEIGHT;

interface Drawn {
  placed: PlacedNode;
  container: Container;
  selection: Graphics;
  texts: Text[];
  subtitle: Text;
}

interface Camera {
  scale: number;
  x: number;
  y: number;
}

/** The map on the page. */
export class MapRenderer {
  private readonly app = new Application();
  private readonly world = new Container();
  private readonly routes = new Container();
  private readonly boxes = new Container();
  private grid: TilingSprite | null = null;
  private drawn = new Map<string, Drawn>();
  /** Every node of the view and its parent, open clusters included. */
  private parents = new Map<string, string | null>();
  private drawnRoutes: Graphics[] = [];
  private readonly fading = new Map<Container, number>();
  private hasFitted = false;
  /**
   * The node clicked last, and whether the click before was on it too: the
   * browser's double-click, which follows the system's double-click speed,
   * opens it then.
   */
  private lastTap: { id: string; isRepeat: boolean; onDouble: () => void } | null = null;
  private dragged = false;
  private cameraStep: (() => void) | null = null;
  private sharpenTimer: number | undefined;
  private restingAlpha = RESTING_ROUTE_ALPHA;
  private pulseStep: (() => void) | null = null;

  constructor(
    private readonly host: HTMLElement,
    private readonly events: MapEvents,
  ) {}

  /** Starts WebGL and the pointer handlers. */
  async start(): Promise<void> {
    await this.app.init({
      resizeTo: this.host,
      background: BACKGROUND,
      antialias: true,
      autoDensity: true,
      resolution: window.devicePixelRatio,
    });
    this.host.appendChild(this.app.canvas);
    this.app.canvas.addEventListener("contextmenu", (event) => {
      event.preventDefault();
    });
    this.grid = dotGrid(this.app.screen.width, this.app.screen.height);
    this.app.stage.addChild(this.grid);
    this.world.addChild(this.routes, this.boxes);
    this.app.stage.addChild(this.world);
    this.app.renderer.on("resize", (width: number, height: number) => {
      if (this.grid === null) return;
      this.grid.width = width;
      this.grid.height = height;
    });
    this.app.ticker.add(() => {
      this.stepFades();
    });
    this.listenForDragging();
    this.listenForDoubleClicks();
    this.listenForWheel();
  }

  /**
   * Draws `scene` in place of the last one. With `anchor`, that node keeps
   * its place on screen; nodes slide from where they were, and new ones
   * fade in from the cluster they came out of.
   */
  draw(scene: Scene, anchor: string | null): void {
    const previous = this.drawn;
    const anchorScreen = this.screenCenterOf(anchor, previous);
    this.clear();
    this.parents = new Map(scene.view.nodes.map((node) => [node.id, node.parent]));
    this.restingAlpha = scene.isChain ? RESTING_CHAIN_ALPHA : RESTING_ROUTE_ALPHA;
    for (const placed of scene.nodes) {
      const drawn = this.nodeOf(placed);
      this.drawn.set(placed.node.id, drawn);
      this.boxes.addChild(drawn.container);
    }
    for (const curve of routeRelationships(scene.nodes, scene.view.relationships)) {
      if (scene.relationships !== null && !scene.relationships.has(curve.position)) continue;
      const graphics = drawCurve(curve);
      graphics.alpha = this.restingAlpha;
      this.routes.addChild(graphics);
      this.drawnRoutes[curve.position] = graphics;
    }
    this.keepOnScreen(anchor, anchorScreen);
    this.slideFrom(previous);
    this.showDetailForZoom();
    this.sharpenTextSoon();
  }

  /** Lights up `path` and dims the rest; `null` shows everything evenly. */
  highlight(path: Path | null, selected: string | null): void {
    const lit = path === null ? null : withClustersAround(path.nodes, this.parents);
    for (const [id, drawn] of this.drawn) {
      const isLit = lit === null || lit.has(id);
      this.fadeTo(drawn.container, isLit ? 1 : 0.2);
      this.fadeTo(drawn.selection, id === selected ? 1 : 0);
    }
    this.drawnRoutes.forEach((graphics, position) => {
      const isLit = path?.relationships.has(position) ?? false;
      this.fadeTo(graphics, path === null ? this.restingAlpha : isLit ? 1 : 0.04);
    });
  }

  /** Moves the camera to frame the node `id` and everything shown under it. */
  frame(id: string): void {
    const boxes = [...this.drawn.values()]
      .filter((drawn) => drawn.placed.node.id === id || this.isUnder(drawn.placed.node, id))
      .map((drawn) => drawn.placed);
    if (boxes.length === 0) return;
    const left = Math.min(...boxes.map((box) => box.x));
    const top = Math.min(
      ...boxes.map((box) => box.y - (box.eyebrow.length > 0 ? EYEBROW_HEIGHT : 0)),
    );
    const right = Math.max(...boxes.map((box) => box.x + box.width));
    const bottom = Math.max(...boxes.map((box) => box.y + box.height));
    this.frameBox(left, top, right - left, bottom - top, 1.3);
  }

  private isUnder(node: ViewNode, ancestor: string): boolean {
    for (let parent = node.parent; parent !== null; parent = this.parents.get(parent) ?? null) {
      if (parent === ancestor) return true;
    }
    return false;
  }

  /**
   * Pulses the outline of the node `id` while something is being asked
   * about it; `null` stops the pulse.
   */
  pulse(id: string | null): void {
    if (this.pulseStep !== null) this.app.ticker.remove(this.pulseStep);
    this.pulseStep = null;
    const outline = id === null ? undefined : this.drawn.get(id)?.selection;
    if (outline === undefined) return;
    const started = performance.now();
    const step = (): void => {
      if (outline.destroyed) {
        this.app.ticker.remove(step);
        return;
      }
      outline.alpha = 0.35 + 0.65 * (0.5 + 0.5 * Math.cos((performance.now() - started) / 260));
    };
    this.pulseStep = step;
    this.app.ticker.add(step);
  }

  /**
   * Fits the whole map, unless that would make it unreadable: then centres
   * on the node `id` at the smallest readable zoom.
   */
  fitAround(id: string): void {
    const bounds = this.world.getLocalBounds();
    const screen = this.app.screen;
    const fitting = Math.min(screen.width / bounds.width, screen.height / bounds.height) * 0.82;
    const placed = this.drawn.get(id)?.placed;
    if (fitting >= READABLE_SCALE || placed === undefined) {
      this.fit();
      return;
    }
    this.moveCamera(
      {
        scale: READABLE_SCALE,
        x: screen.width / 2 - (placed.x + placed.width / 2) * READABLE_SCALE,
        y: screen.height / 2 - (placed.y + placed.height / 2) * READABLE_SCALE,
      },
      true,
    );
  }

  /** Moves the camera to fit the whole map. */
  fit(): void {
    const bounds = this.world.getLocalBounds();
    this.frameBox(bounds.x, bounds.y, bounds.width, bounds.height, 1.4);
  }

  /** Zooms by `factor` around the middle of the screen. */
  zoomBy(factor: number): void {
    const { width, height } = this.app.screen;
    this.moveCamera(this.zoomedCamera(factor, { x: width / 2, y: height / 2 }), true);
  }

  private frameBox(x: number, y: number, width: number, height: number, maxScale: number): void {
    if (width === 0 || height === 0) return;
    const screen = this.app.screen;
    const scale = Math.min(screen.width / width, screen.height / height, maxScale) * 0.82;
    this.moveCamera(
      {
        scale,
        x: screen.width / 2 - (x + width / 2) * scale,
        y: screen.height / 2 - (y + height / 2) * scale,
      },
      true,
    );
  }

  private clear(): void {
    this.fading.clear();
    for (const layer of [this.routes, this.boxes]) {
      for (const child of layer.removeChildren()) child.destroy({ children: true });
    }
    this.drawn = new Map();
    this.drawnRoutes = [];
  }

  /**
   * A node's box. An open node is outlined a little brighter and marked
   * `−`, one that can open is marked `+`; double-clicking does what the
   * mark says.
   */
  private nodeOf(placed: PlacedNode): Drawn {
    const { node, width, height } = placed;
    const canOpen = node.child_count > 0;
    const container = new Container();
    container.position.set(placed.x, placed.y);
    const stroke = node.is_open ? OPEN_STROKE : canOpen ? BOX_STROKE_OPENABLE : BOX_STROKE;
    const box = new Graphics()
      .roundRect(0, 0, width, height, 10)
      .fill({ color: node.is_open ? OPEN_FILL : BOX_FILL })
      .stroke({ width: 1, color: stroke });
    const hover = outline(width, height, 10, HOVER_STROKE, 1);
    this.interactive(box, hover, node, () => {
      if (node.is_open) this.events.close(node.id);
      else if (canOpen) this.events.open(node.id);
    });
    const selection = outline(width, height, 10, SELECTED_STROKE, 1.5);
    const label = text(node.label, LABEL_STYLE, TEXT_LEFT, 7);
    const subtitle = text(placed.caption, SUBTITLE_STYLE, TEXT_LEFT, 26);
    container.addChild(box, kindDot(node.kind, 16, 16), label, subtitle);
    // `addChild` with nothing to add throws in Pixi, which reads its first argument.
    for (const part of this.eyebrowOf(placed.eyebrow)) container.addChild(part);
    if (canOpen) {
      const mark = text(node.is_open ? "−" : "+", MARK_STYLE, width - MARK_WIDTH + 2, 13);
      container.addChild(mark);
    }
    container.addChild(hover, selection);
    return { placed, container, selection, texts: [label, subtitle], subtitle };
  }

  /**
   * The eyebrow naming the open clusters a box sits in, outermost first:
   * each part closes its cluster when clicked, and brightens under the
   * pointer to say so.
   */
  private eyebrowOf(parts: readonly EyebrowPart[]): Text[] {
    const drawn: Text[] = [];
    let x = EYEBROW_LEFT;
    parts.forEach((part, index) => {
      if (index > 0) {
        const separator = text(EYEBROW_SEPARATOR, EYEBROW_STYLE, x, EYEBROW_TOP);
        drawn.push(separator);
        x += separator.width;
      }
      const name = text(part.label, EYEBROW_STYLE, x, EYEBROW_TOP);
      name.eventMode = "static";
      name.cursor = "pointer";
      name.on("pointerover", () => {
        name.style.fill = EYEBROW_HOVER;
      });
      name.on("pointerout", () => {
        name.style.fill = EYEBROW_COLOR;
      });
      name.on("pointertap", (event) => {
        event.stopPropagation();
        if (event.button !== 0 || this.dragged) return;
        this.lastTap = null;
        this.events.close(part.id);
      });
      drawn.push(name);
      x += name.width;
    });
    return drawn;
  }

  /**
   * Hovering shows `hover`; a click selects `node`, and a double-click on
   * it runs `onDouble`.
   */
  private interactive(
    target: Graphics,
    hover: Graphics,
    node: ViewNode,
    onDouble: () => void,
  ): void {
    target.eventMode = "static";
    target.cursor = "pointer";
    target.on("pointerover", () => {
      this.fadeTo(hover, 1);
    });
    target.on("pointerout", () => {
      this.fadeTo(hover, 0);
    });
    target.on("rightclick", (event) => {
      event.stopPropagation();
      this.events.menu(node, { x: event.client.x, y: event.client.y });
    });
    target.on("pointertap", (event) => {
      event.stopPropagation();
      if (event.button !== 0) return;
      if (this.dragged) return;
      this.lastTap = { id: node.id, isRepeat: this.lastTap?.id === node.id, onDouble };
      this.events.select(node.id);
    });
  }

  private fadeTo(target: Container, alpha: number): void {
    if (target.alpha === alpha) {
      this.fading.delete(target);
      return;
    }
    this.fading.set(target, alpha);
  }

  private stepFades(): void {
    for (const [target, alpha] of this.fading) {
      if (target.destroyed) {
        this.fading.delete(target);
        continue;
      }
      const next = target.alpha + (alpha - target.alpha) * FADE_RATE;
      target.alpha = Math.abs(alpha - next) < 0.01 ? alpha : next;
      if (target.alpha === alpha) this.fading.delete(target);
    }
  }

  private screenCenterOf(id: string | null, drawn: ReadonlyMap<string, Drawn>): Point | null {
    const placed = id === null ? undefined : drawn.get(id)?.placed;
    if (placed === undefined) return null;
    return this.world.toGlobal({ x: placed.x + placed.width / 2, y: placed.y + placed.height / 2 });
  }

  /** Moves the map so `anchor` is back at `screen`; fits the first map. */
  private keepOnScreen(anchor: string | null, screen: Point | null): void {
    const now = this.screenCenterOf(anchor, this.drawn);
    if (screen !== null && now !== null) {
      this.setCamera({
        scale: this.world.scale.x,
        x: this.world.position.x + screen.x - now.x,
        y: this.world.position.y + screen.y - now.y,
      });
      return;
    }
    if (this.hasFitted) return;
    this.hasFitted = true;
    const bounds = this.world.getLocalBounds();
    const { width, height } = this.app.screen;
    const scale = Math.min(width / bounds.width, height / bounds.height, 1.4) * 0.82;
    this.setCamera({
      scale,
      x: width / 2 - (bounds.x + bounds.width / 2) * scale,
      y: height / 2 - (bounds.y + bounds.height / 2) * scale,
    });
  }

  /** Slides each node from where it was; a new node grows out of its cluster's old place. */
  private slideFrom(previous: ReadonlyMap<string, Drawn>): void {
    if (previous.size === 0) return;
    const moves: { container: Container; from: Point; to: Point }[] = [];
    for (const { placed, container } of this.drawn.values()) {
      const before = previous.get(placed.node.id);
      const origin = before ?? this.nearestDrawnAround(placed.node.id, previous);
      if (before === undefined) {
        container.alpha = 0;
        this.fadeTo(container, 1);
      }
      if (origin === undefined) continue;
      moves.push({
        container,
        from: { x: origin.placed.x, y: origin.placed.y },
        to: { x: placed.x, y: placed.y },
      });
    }
    this.routes.alpha = 0;
    const started = performance.now();
    const step = (): void => {
      const eased = easeInOut((performance.now() - started) / MOVE_MS);
      for (const { container, from, to } of moves) {
        container.position.set(from.x + (to.x - from.x) * eased, from.y + (to.y - from.y) * eased);
      }
      if (eased < 1) return;
      this.app.ticker.remove(step);
      this.fadeTo(this.routes, 1);
    };
    this.app.ticker.add(step);
  }

  /** The nearest cluster around `id` that `previous` drew as a box: where a new node grows from. */
  private nearestDrawnAround(id: string, previous: ReadonlyMap<string, Drawn>): Drawn | undefined {
    for (
      let parent = this.parents.get(id) ?? null;
      parent !== null;
      parent = this.parents.get(parent) ?? null
    ) {
      const drawn = previous.get(parent);
      if (drawn !== undefined) return drawn;
    }
    return undefined;
  }

  private setCamera(camera: Camera): void {
    this.world.scale.set(camera.scale);
    this.world.position.set(camera.x, camera.y);
    if (this.grid !== null) {
      this.grid.tileScale.set(camera.scale);
      this.grid.tilePosition.set(camera.x, camera.y);
      this.grid.alpha = Math.min(1, Math.max(0, (camera.scale - 0.25) * 2));
    }
    this.showDetailForZoom();
    this.sharpenTextSoon();
  }

  /** Moves the camera to `target`, gliding there when `glides`. */
  private moveCamera(target: Camera, glides: boolean): void {
    if (this.cameraStep !== null) this.app.ticker.remove(this.cameraStep);
    this.cameraStep = null;
    if (!glides) {
      this.setCamera(target);
      return;
    }
    const from: Camera = {
      scale: this.world.scale.x,
      x: this.world.position.x,
      y: this.world.position.y,
    };
    const started = performance.now();
    const step = (): void => {
      const eased = easeInOut((performance.now() - started) / CAMERA_MS);
      this.setCamera({
        scale: from.scale + (target.scale - from.scale) * eased,
        x: from.x + (target.x - from.x) * eased,
        y: from.y + (target.y - from.y) * eased,
      });
      if (eased < 1) return;
      this.app.ticker.remove(step);
      this.cameraStep = null;
    };
    this.cameraStep = step;
    this.app.ticker.add(step);
  }

  /** The camera after zooming by `factor` with `pointer` staying put. */
  private zoomedCamera(factor: number, pointer: Point): Camera {
    const scale = Math.min(4, Math.max(0.04, this.world.scale.x * factor));
    const ratio = scale / this.world.scale.x;
    return {
      scale,
      x: pointer.x - (pointer.x - this.world.position.x) * ratio,
      y: pointer.y - (pointer.y - this.world.position.y) * ratio,
    };
  }

  private showDetailForZoom(): void {
    const showsSubtitles = this.world.scale.x >= SUBTITLE_MIN_SCALE;
    for (const drawn of this.drawn.values()) drawn.subtitle.visible = showsSubtitles;
  }

  /** Once zooming pauses, renders text at the resolution it is shown at, so it stays crisp. */
  private sharpenTextSoon(): void {
    window.clearTimeout(this.sharpenTimer);
    this.sharpenTimer = window.setTimeout(() => {
      const wanted = Math.min(8, Math.max(1, window.devicePixelRatio * this.world.scale.x * 1.25));
      const resolution = Math.ceil(wanted * 2) / 2;
      for (const drawn of this.drawn.values()) {
        for (const shown of drawn.texts) {
          if (shown.resolution !== resolution) shown.resolution = resolution;
        }
      }
    }, 140);
  }

  /** Dragging anywhere pans; a click on the background clears the selection. */
  private listenForDragging(): void {
    const stage = this.app.stage;
    stage.eventMode = "static";
    stage.hitArea = this.app.screen;
    let start: Point | null = null;
    let last: Point | null = null;
    stage.on("pointerdown", (event) => {
      start = { x: event.global.x, y: event.global.y };
      last = start;
      this.dragged = false;
    });
    stage.on("pointermove", (event) => {
      if (start === null || last === null) return;
      const moved = Math.hypot(event.global.x - start.x, event.global.y - start.y);
      if (moved > DRAG_THRESHOLD) this.dragged = true;
      if (!this.dragged) return;
      this.setCamera({
        scale: this.world.scale.x,
        x: this.world.position.x + event.global.x - last.x,
        y: this.world.position.y + event.global.y - last.y,
      });
      last = { x: event.global.x, y: event.global.y };
    });
    const stop = (): void => {
      start = null;
      last = null;
    };
    stage.on("pointerup", stop);
    stage.on("pointerupoutside", stop);
    stage.on("pointertap", (event) => {
      if (event.button !== 0 || this.dragged) return;
      this.lastTap = null;
      this.events.select(null);
    });
  }

  /**
   * Opens a node on the browser's double-click, when both clicks were on it.
   * Its clicks have already been taken by then, so the node is the last one
   * clicked; timing clicks here instead missed double-clicks slower than
   * that timer, or delayed by the work the first click started.
   */
  private listenForDoubleClicks(): void {
    this.app.canvas.addEventListener("dblclick", () => {
      const tap = this.lastTap;
      if (tap === null || !tap.isRepeat || this.dragged) return;
      this.lastTap = null;
      tap.onDouble();
    });
  }

  /**
   * A trackpad's two-finger scroll pans and its pinch (sent with Ctrl)
   * zooms; ⌘-scroll and a mouse wheel's notches zoom too.
   */
  private listenForWheel(): void {
    this.app.canvas.addEventListener(
      "wheel",
      (event) => {
        event.preventDefault();
        const pointer = { x: event.offsetX, y: event.offsetY };
        if (event.ctrlKey || event.metaKey || isMouseWheel(event)) {
          const sensitivity = event.ctrlKey ? 0.012 : 0.004;
          const factor = Math.exp(-event.deltaY * sensitivity);
          this.moveCamera(this.zoomedCamera(factor, pointer), isMouseWheel(event));
          return;
        }
        this.moveCamera(
          {
            scale: this.world.scale.x,
            x: this.world.position.x - event.deltaX,
            y: this.world.position.y - event.deltaY,
          },
          false,
        );
      },
      { passive: false },
    );
  }
}

/** A mouse wheel scrolls in lines or in large whole notches; a trackpad in small pixel steps. */
function isMouseWheel(event: WheelEvent): boolean {
  if (event.deltaMode !== WheelEvent.DOM_DELTA_PIXEL) return true;
  return event.deltaX === 0 && Number.isInteger(event.deltaY) && Math.abs(event.deltaY) >= 50;
}

/** Each lit node, and every open cluster around one, which its eyebrow names. */
function withClustersAround(
  nodes: ReadonlySet<string>,
  parents: ReadonlyMap<string, string | null>,
): Set<string> {
  const lit = new Set(nodes);
  for (const id of nodes) {
    let parent = parents.get(id) ?? null;
    while (parent !== null && !lit.has(parent)) {
      lit.add(parent);
      parent = parents.get(parent) ?? null;
    }
  }
  return lit;
}

function easeInOut(progress: number): number {
  const clamped = Math.min(1, Math.max(0, progress));
  return clamped < 0.5 ? 4 * clamped ** 3 : 1 - (-2 * clamped + 2) ** 3 / 2;
}

function text(content: string, style: TextStyleOptions, x: number, y: number): Text {
  const drawn = new Text({ text: content, style, resolution: 2 });
  drawn.position.set(x, y);
  return drawn;
}

function kindDot(kind: NodeKind, x: number, y: number): Graphics {
  return new Graphics().circle(x, y, 4).fill({ color: KIND_COLORS[kind] });
}

/** An outline around a box, hidden until faded in. */
function outline(
  width: number,
  height: number,
  radius: number,
  color: number,
  lineWidth: number,
): Graphics {
  const drawn = new Graphics()
    .roundRect(-2, -2, width + 4, height + 4, radius + 2)
    .stroke({ width: lineWidth, color });
  drawn.alpha = 0;
  return drawn;
}

/** A faint dot grid, tiled across the screen and moved with the camera. */
function dotGrid(width: number, height: number): TilingSprite {
  const canvas = document.createElement("canvas");
  canvas.width = GRID_SPACING;
  canvas.height = GRID_SPACING;
  const context = canvas.getContext("2d");
  if (context !== null) {
    context.fillStyle = `#${GRID_DOT.toString(16).padStart(6, "0")}`;
    context.beginPath();
    context.arc(GRID_SPACING / 2, GRID_SPACING / 2, 1.1, 0, Math.PI * 2);
    context.fill();
  }
  return new TilingSprite({ texture: Texture.from(canvas), width, height });
}

/** A relationship's curve, thicker for more relationships, with a small arrowhead. */
function drawCurve(curve: Curve): Graphics {
  const { start, control1, control2, end } = curve;
  const width = Math.min(3.2, 1.1 + Math.log2(curve.relationship.count) * 0.35);
  const color = RELATIONSHIP_COLORS[curve.relationship.kind];
  const graphics = new Graphics()
    .moveTo(start.x, start.y)
    .bezierCurveTo(control1.x, control1.y, control2.x, control2.y, end.x, end.y)
    .stroke({ width, color, cap: "round" });
  const angle = Math.atan2(end.y - control2.y, end.x - control2.x);
  const size = 4.5 + width;
  graphics
    .poly([
      end.x,
      end.y,
      end.x - size * Math.cos(angle - 0.42),
      end.y - size * Math.sin(angle - 0.42),
      end.x - size * Math.cos(angle + 0.42),
      end.y - size * Math.sin(angle + 0.42),
    ])
    .fill({ color });
  return graphics;
}

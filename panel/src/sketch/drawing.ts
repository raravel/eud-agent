import {
  ActiveSelection, Canvas, Circle, Ellipse, FabricImage, FabricObject, Group,
  IText, Path, PencilBrush, Point, Polygon, Rect, Triangle, util,
} from "fabric";
import { SketchPng } from "@/lib/attachments";
import { blank, dataUrl, mapPoint, type Sheet, type Sketch } from "./model";

export const tools = [
  "select", "pan", "pen", "marker", "eraser", "line", "curve", "arrow", "both",
  "rectangle", "rounded", "ellipse", "triangle", "diamond", "text", "bubble", "number",
] as const;
export type Tool = typeof tools[number];
type Mark = FabricObject & { mark?: Tool; endpoints?: number[][] };
const extra = ["mark", "endpoints"];
const styleDefaults = { color: "#e83f52", width: 4, opacity: 1, fill: false, dash: false, size: 26 };
type Style = typeof styleDefaults;
const fontFamily = "Arial, Malgun Gothic, sans-serif";

function lineShape(tool: Tool, a: Point, b: Point, width: number) {
  const angle = Math.atan2(b.y - a.y, b.x - a.x);
  const head = Math.min(a.distanceFrom(b) * 0.35, width * 4 + 6);
  const wing = (p: Point, side: number) => {
    const end = (d: number) => [p.x + side * head * Math.cos(angle + d), p.y + side * head * Math.sin(angle + d)];
    return ["M", ...end(-0.52), "L", p.x, p.y, ...end(0.52)];
  };
  const path = ["M", a.x, a.y, ...(tool === "curve"
    ? ["Q", (a.x + b.x + b.y - a.y) / 2, (a.y + b.y + a.x - b.x) / 2] : ["L"]), b.x, b.y];
  if (tool === "arrow" || tool === "both") path.push(...wing(b, -1));
  if (tool === "both") path.push(...wing(a, 1));
  const shape = new Path(path.join(" "));
  shape.set("endpoints", [a, b].map((p) => [p.x - shape.pathOffset.x, p.y - shape.pathOffset.y]));
  return shape;
}

function shape(tool: Tool, a: Point, b: Point, style: Style): Mark {
  const left = Math.min(a.x, b.x), top = Math.min(a.y, b.y);
  const w = Math.abs(b.x - a.x), h = Math.abs(b.y - a.y);
  const box = { left: left + w / 2, top: top + h / 2, width: w, height: h };
  let obj: Mark;
  switch (tool) {
    case "rectangle":
    case "rounded": {
      const r = tool === "rounded" ? Math.min(w, h) * 0.2 : 0;
      obj = new Rect({ ...box, rx: r, ry: r });
      break;
    }
    case "ellipse": obj = new Ellipse({ ...box, rx: w / 2, ry: h / 2 }); break;
    case "triangle": obj = new Triangle(box); break;
    case "diamond": obj = new Polygon([
      { x: left + w / 2, y: top }, { x: left + w, y: top + h / 2 },
      { x: left + w / 2, y: top + h }, { x: left, y: top + h / 2 },
    ]); break;
    case "bubble": obj = new Polygon([
      [0, 0], [1, 0], [1, .78], [.4, .78], [.2, 1], [.24, .78], [0, .78],
    ].map(([x, y]) => ({ x: left + w * x, y: top + h * y }))); break;
    default: obj = lineShape(tool, a, b, style.width);
  }
  return obj.set({
    mark: tool, fill: !obj.endpoints && style.fill ? style.color + "44" : null,
    stroke: style.color, strokeWidth: style.width, opacity: style.opacity, strokeLineCap: "round",
    strokeLineJoin: "round", strokeDashArray: style.dash ? [style.width * 3, style.width * 2] : null,
  });
}

export function describe(sketch: Sheet, marks: Mark[]) {
  if (!sketch.region) return undefined;
  const { bounds, layers, rows } = sketch.region;
  const describeOne = (o: Mark): object => {
    if (o.mark !== "number" && o instanceof Group) return { group: o.getObjects().map(describeOne) };
    const transform = o.calcTransformMatrix();
    const corners = [-1, 1].flatMap((x) => [-1, 1].map((y) =>
      util.transformPoint(new Point(x * o.width / 2, y * o.height / 2), transform)));
    const xs = corners.map((p) => p.x), ys = corners.map((p) => p.y);
    const x = Math.min(...xs), y = Math.min(...ys);
    const label = o instanceof Group ? o.item(1) : o;
    return {
      type: o.mark ?? o.type, color: o instanceof Group ? o.item(0).fill : o.stroke ?? o.fill,
      text: label instanceof IText ? label.text : undefined,
      xy: mapPoint(sketch, { x, y }),
      wh: [Math.round(Math.max(...xs) - x), Math.round(Math.max(...ys) - y)],
      endpoints: o.endpoints?.map(([x, y]) => mapPoint(sketch, util.transformPoint(new Point(x, y), transform))),
    };
  };
  return JSON.stringify({
    units: "absolute SC map pixels, top-left origin, 32px/tile. Crop in tiles, exclusive right/bottom.",
    crop: bounds, layers, masked: !!rows, marks: marks.map(describeOne),
  });
}

export class Drawing {
  canvas: Canvas;
  sheet = blank;
  grid = false;
  coordinates = false;
  snap = false;
  style = { ...styleDefaults };
  tool: Tool = "pen";
  past: Sketch[] = [];
  future: Sketch[] = [];
  private start?: Point;
  private pan?: Point;
  private pending?: FabricObject;
  private observer: ResizeObserver;
  private notify: () => void;
  private updateCursor: (value: string) => void;
  private disposed = false;
  private version = 0;
  loading = false;

  constructor(el: HTMLCanvasElement, host: HTMLElement, notify: () => void, cursor: (value: string) => void) {
    this.notify = notify;
    this.updateCursor = cursor;
    const c = this.canvas = new Canvas(el, { preserveObjectStacking: true, enableRetinaScaling: true });
    c.freeDrawingBrush = new PencilBrush(c);
    c.on("object:added", ({ target }) => {
      if (target instanceof IText) target.hiddenTextareaContainer = host;
    });
    this.observer = new ResizeObserver(() => {
      if (!host.clientWidth || !host.clientHeight) return;
      c.setDimensions({ width: host.clientWidth, height: host.clientHeight });
      this.fit();
    });
    this.observer.observe(host);
    c.on("before:render", ({ ctx }) => {
      ctx.save();
      ctx.transform(...c.viewportTransform);
      ctx.fillStyle = "#fff";
      ctx.fillRect(0, 0, this.sheet.width, this.sheet.height);
      ctx.restore();
    });
    c.on("after:render", ({ ctx }) => this.overlay(ctx));
    c.on("mouse:wheel", ({ e, viewportPoint }) => {
      e.preventDefault();
      e.stopPropagation();
      this.zoom(Math.exp(-e.deltaY * .0015), viewportPoint);
    });
    c.on("mouse:down", ({ scenePoint, viewportPoint, target, e }) => {
      if (this.loading || ("button" in e && e.button !== 0)) return;
      if (this.tool === "pan") { this.pan = viewportPoint; return; }
      if (this.tool === "select" || c.isDrawingMode) return;
      const p = this.snapped(scenePoint);
      if (!this.inside(p)) return;
      if (this.tool === "text") {
        const text = new IText("", {
          left: p.x, top: p.y, originX: "left", originY: "top", fontFamily,
          fontSize: this.style.size / c.getZoom(), fill: this.style.color, opacity: this.style.opacity,
        });
        text.set("mark", "text");
        this.use("select");
        c.add(text);
        c.setActiveObject(text);
        text.enterEditing();
        return;
      }
      if (this.tool === "number") {
        const n = c.getObjects().filter((o: Mark) => o.mark === "number").length + 1;
        const radius = this.style.size * .7 / c.getZoom();
        const badge = new Group([
          new Circle({ radius, fill: this.style.color }),
          new IText(String(n), { fontSize: radius, fontFamily, fill: "white", fontWeight: "bold" }),
        ], { left: p.x, top: p.y, opacity: this.style.opacity });
        badge.set("mark", "number");
        c.add(badge);
        this.record();
        return;
      }
      this.start = p;
      if (this.tool === "eraser" && target) c.remove(target);
    });
    c.on("mouse:move", ({ scenePoint, viewportPoint, target }) => {
      if (this.pan) {
        c.relativePan(viewportPoint.subtract(this.pan));
        this.pan = viewportPoint;
        return;
      }
      const p = this.snapped(scenePoint);
      const [x, y] = mapPoint(this.sheet, p);
      const size = this.start ? " · " + Math.round(Math.abs(p.x - this.start.x)) + " × " +
        Math.round(Math.abs(p.y - this.start.y)) : "";
      this.updateCursor(this.inside(p) ? x + ", " + y + " px" + size +
        (this.sheet.region ? "  [" + Math.floor(x / 32) + ", " + Math.floor(y / 32) + "]" : "") : "");
      if (!this.start) return;
      if (this.tool === "eraser") {
        if (target) c.remove(target);
        return;
      }
      if (this.pending) c.remove(this.pending);
      const end = new Point(Math.max(0, Math.min(p.x, this.sheet.width)), Math.max(0, Math.min(p.y, this.sheet.height)));
      this.pending = shape(this.tool, this.start, end, { ...this.style, width: this.style.width / c.getZoom() });
      c.add(this.pending);
    });
    c.on("mouse:up", () => {
      this.pan = undefined;
      if (!this.start) return;
      this.start = undefined;
      if (this.pending) {
        const obj = this.pending;
        this.pending = undefined;
        this.use("select");
        c.setActiveObject(obj);
      }
      this.record();
    });
    c.on("path:created", ({ path }) => { path.set("mark", this.tool); this.record(); });
    c.on("object:modified", () => this.record());
    c.on("text:editing:exited", ({ target }) => {
      if (!target.text.trim()) c.remove(target);
      this.record();
    });
    c.on("object:moving", ({ target }) => {
      if (!this.snap) return;
      const origin = util.transformPoint(new Point(-target.width / 2, -target.height / 2), target.calcTransformMatrix());
      const correction = this.snapped(origin).subtract(origin);
      target.set({ left: target.left + correction.x, top: target.top + correction.y });
    });
    c.on("selection:created", notify);
    c.on("selection:updated", notify);
    c.on("selection:cleared", notify);
    this.use("pen");
    this.record();
  }

  dispose() {
    this.disposed = true;
    this.version++;
    this.observer.disconnect();
    void this.canvas.dispose();
  }

  private inside(p: Point) {
    return p.x >= 0 && p.y >= 0 && p.x <= this.sheet.width && p.y <= this.sheet.height;
  }

  private snapped(p: Point) {
    return this.snap ? new Point(Math.round(p.x / 32) * 32, Math.round(p.y / 32) * 32) : p;
  }

  private overlay(ctx: CanvasRenderingContext2D) {
    const { width, height } = this.sheet;
    const c = this.canvas;
    ctx.save();
    ctx.transform(...c.viewportTransform);
    ctx.fillStyle = "#161b25";
    ctx.beginPath();
    ctx.rect(-100000, -100000, 200000, 200000);
    ctx.rect(0, 0, width, height);
    ctx.fill("evenodd");
    if (this.grid || this.coordinates) {
      ctx.beginPath();
      ctx.rect(0, 0, width, height);
      ctx.clip();
      ctx.strokeStyle = "rgba(75,150,230,.42)";
      ctx.lineWidth = .75 / c.getZoom();
      ctx.beginPath();
      const step = Math.max(1, Math.ceil(82 / (32 * c.getZoom()))) * 32;
      ctx.font = 11 / c.getZoom() + "px monospace";
      ctx.fillStyle = "#0284c7";
      for (let x = 0; x < width; x += 32) {
        ctx.moveTo(x, 0); ctx.lineTo(x, height);
        if (this.coordinates && !(x % step)) ctx.fillText(String(mapPoint(this.sheet, { x, y: 0 })[0]), x + 2, 13 / c.getZoom());
      }
      for (let y = 0; y < height; y += 32) {
        ctx.moveTo(0, y); ctx.lineTo(width, y);
        if (this.coordinates && y && !(y % step)) ctx.fillText(String(mapPoint(this.sheet, { x: 0, y })[1]), 2, y);
      }
      if (this.grid) ctx.stroke();
    }
    ctx.restore();
  }

  fit() {
    const c = this.canvas;
    const z = Math.max(.01, Math.min((c.width - 40) / this.sheet.width, (c.height - 40) / this.sheet.height, 4));
    c.setViewportTransform([z, 0, 0, z, (c.width - this.sheet.width * z) / 2, (c.height - this.sheet.height * z) / 2]);
    this.brush();
    this.notify();
  }

  zoom(factor: number, at = new Point(this.canvas.width / 2, this.canvas.height / 2)) {
    const c = this.canvas;
    c.zoomToPoint(at, Math.min(16, Math.max(.01, c.getZoom() * factor)));
    this.brush();
    this.notify();
  }

  private brush() {
    const brush = this.canvas.freeDrawingBrush!;
    const marker = this.tool === "marker";
    brush.color = this.style.color + Math.max(1, Math.round(this.style.opacity * (marker ? 85 : 255))).toString(16).padStart(2, "0");
    brush.width = this.style.width * (marker ? 5 : 1) / this.canvas.getZoom();
    brush.strokeDashArray = this.style.dash ? [brush.width * 3, brush.width * 2] : null;
  }

  use(tool: Tool) {
    const c = this.canvas;
    this.tool = tool;
    if (tool !== "select") c.discardActiveObject();
    c.selection = tool === "select";
    c.skipTargetFind = tool !== "select" && tool !== "eraser";
    c.isDrawingMode = tool === "pen" || tool === "marker";
    c.defaultCursor = tool === "pan" ? "grab" : tool === "select" ? "default" : "crosshair";
    c.hoverCursor = tool === "eraser" ? "crosshair" : "move";
    this.brush();
    c.requestRenderAll();
    this.notify();
  }

  styleChange(change: Partial<Style>, commit = true) {
    Object.assign(this.style, change);
    const c = this.canvas;
    for (const obj of c.getActiveObjects() as Mark[]) {
      if (change.opacity !== undefined) obj.set("opacity", change.opacity);
      if (obj instanceof IText) {
        if (change.color) obj.set("fill", change.color);
        if (change.size) obj.set("fontSize", change.size / c.getZoom());
      } else if (obj.mark === "number" && obj instanceof Group && change.color) {
        obj.item(0).set("fill", change.color);
      } else if (!(obj instanceof Group || obj instanceof FabricImage)) {
        if (change.color) obj.set("stroke", change.color);
        if (change.width) obj.set("strokeWidth", change.width / c.getZoom());
        if (change.dash !== undefined) obj.set("strokeDashArray", change.dash ? [obj.strokeWidth * 3, obj.strokeWidth * 2] : null);
        if (!obj.endpoints && change.fill !== undefined) obj.set("fill", change.fill ? this.style.color + "44" : null);
      }
      obj.setCoords();
    }
    this.brush();
    if (commit && c.getActiveObject()) this.record();
    c.requestRenderAll();
    this.notify();
  }

  snapshot(): Sketch {
    return { sheet: this.sheet, objects: this.canvas.toObject(extra).objects,
      grid: this.grid, coordinates: this.coordinates, snap: this.snap };
  }

  record() {
    if (this.loading || this.disposed) return;
    this.past = [...this.past.slice(-49), this.snapshot()];
    this.future = [];
    this.notify();
  }

  async restore(state: Sketch, initial = false) {
    const token = ++this.version;
    this.loading = true;
    this.notify();
    try {
      const [objects, background] = await Promise.all([
        util.enlivenObjects<FabricObject>(state.objects),
        state.sheet.image ? FabricImage.fromURL(state.sheet.image) : undefined,
      ]);
      if (token !== this.version) return;
      const c = this.canvas;
      const changed = this.sheet !== state.sheet;
      c.discardActiveObject();
      c.clear();
      this.sheet = state.sheet;
      this.grid = state.grid;
      this.coordinates = state.coordinates;
      this.snap = state.snap;
      if (background) {
        background.set({ left: 0, top: 0, originX: "left", originY: "top",
          scaleX: this.sheet.width / background.width, scaleY: this.sheet.height / background.height });
        c.backgroundImage = background;
      }
      c.add(...objects);
      if (changed) this.fit();
      if (initial) { this.past = [state]; this.future = []; }
      c.requestRenderAll();
    } finally {
      if (token === this.version) { this.loading = false; this.notify(); }
    }
  }

  async background(sheet: Sheet, preserve = false) {
    await this.restore({ ...this.snapshot(), sheet, objects: preserve ? this.snapshot().objects : [] });
    this.record();
  }

  async image(file: File) {
    const image = await dataUrl(file);
    const obj = await FabricImage.fromURL(image);
    if (this.disposed) return;
    if (!this.sheet.image && !this.canvas.size()) {
      await this.background({ width: obj.width, height: obj.height, image });
    } else {
      obj.scale(Math.min(this.sheet.width * .7 / obj.width, this.sheet.height * .7 / obj.height, 1));
      obj.set({ left: this.sheet.width / 2, top: this.sheet.height / 2 });
      this.use("select");
      this.canvas.add(obj);
      this.canvas.setActiveObject(obj);
      this.record();
    }
  }

  async history(redo = false) {
    if (this.loading || (redo ? !this.future.length : this.past.length < 2)) return;
    if (redo) this.past.push(this.future.pop()!);
    else this.future.push(this.past.pop()!);
    await this.restore(this.past.at(-1)!);
  }

  async action(action: string) {
    const c = this.canvas;
    const active = c.getActiveObject();
    const all = c.getActiveObjects();
    if (action === "all" && c.size()) {
      this.use("select");
      c.discardActiveObject();
      c.setActiveObject(new ActiveSelection(c.getObjects(), { canvas: c }));
      c.requestRenderAll();
      return;
    }
    if (!active) return;
    c.discardActiveObject();
    if (action === "delete") c.remove(...all);
    if (action === "front") all.forEach((o) => c.bringObjectToFront(o));
    if (action === "back") all.reverse().forEach((o) => c.sendObjectToBack(o));
    if (action === "group" && all.length > 1) {
      c.remove(...all);
      const group = new Group(all);
      c.add(group);
      c.setActiveObject(group);
    }
    if (action === "ungroup" && active instanceof Group && !(active instanceof ActiveSelection)) {
      c.remove(active);
      const items = active.removeAll();
      c.add(...items);
      c.setActiveObject(new ActiveSelection(items, { canvas: c }));
    }
    if (action === "copy") {
      const copies = await Promise.all(all.map((obj) => obj.clone(extra)));
      if (this.disposed) return;
      for (const obj of copies) obj.set({ left: obj.left + 16, top: obj.top + 16 });
      c.add(...copies);
      c.setActiveObject(copies.length === 1 ? copies[0] : new ActiveSelection(copies, { canvas: c }));
    }
    if (action === "alignX" || action === "alignY") {
      const axis = action === "alignX" ? "left" : "top";
      const edge = Math.min(...all.map((obj) => obj.getBoundingRect()[axis]));
      for (const obj of all) {
        obj.set(axis, obj[axis] + edge - obj.getBoundingRect()[axis]);
        obj.setCoords();
      }
    }
    c.requestRenderAll();
    this.record();
  }

  async export() {
    const c = this.canvas;
    c.discardActiveObject();
    const sketch = this.snapshot();
    const note = describe(this.sheet, c.getObjects());
    const prev = c.viewportTransform;
    const { width, height } = this.sheet;
    let scale = Math.min(2, 3072 / Math.max(width, height));
    try {
      c.setViewportTransform([1, 0, 0, 1, 0, 0]);
      while (true) {
        const output = c.toCanvasElement(scale, { width, height });
        const png = await new Promise<Blob>((resolve, reject) =>
          output.toBlob((blob) => blob ? resolve(blob) : reject(new Error("PNG"))));
        if (png.size <= 5 * 1024 * 1024) {
          return { sketch, note, file: new SketchPng([png], "Sketch-" + crypto.randomUUID().slice(0, 8) + ".png", { type: "image/png" }) };
        }
        scale *= .75;
      }
    } finally {
      c.setViewportTransform(prev);
    }
  }
}

import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { Group, IText } from "fabric";
import {
  AlignStartHorizontal, AlignStartVertical, ArrowLeftRight, ArrowUpRight, BringToFront,
  Check, Circle, CircleDot, Copy, Diamond, Eraser, Focus, Group as GroupIcon, Hand,
  Highlighter, ImagePlus, Map, MessageSquare, Minus, MousePointer2, Paperclip,
  Pen, Plus, Redo2, SendToBack, Spline, Square, SquareRoundCorner, Trash2, Triangle,
  Type, Undo2, Ungroup, X, type LucideIcon,
} from "lucide-react";
import { Drawing, tools, type Tool } from "./drawing";
import { blank, layerNames, sketchStore, type Region, type SketchMap } from "./model";
import { savedMap, mapSheet } from "./maps";
import { LayerPicker, MapPicker } from "./MapPicker";
import { cellsToRows, selectionBounds } from "@/map/selectionMask";
import type { SketchResult } from "./SketchButton";
import "./sketch.css";

const icons: Record<Tool, LucideIcon> = {
  select: MousePointer2, pan: Hand, pen: Pen, marker: Highlighter, eraser: Eraser,
  line: Minus, curve: Spline, arrow: ArrowUpRight, both: ArrowLeftRight, rectangle: Square,
  rounded: SquareRoundCorner, ellipse: Circle, triangle: Triangle, diamond: Diamond,
  text: Type, bubble: MessageSquare, number: CircleDot,
};
const shortcuts: Record<string, Tool> = {
  v: "select", h: "pan", p: "pen", e: "eraser", r: "rectangle", o: "ellipse", a: "arrow", t: "text",
};
const colors = ["#e83f52", "#f97316", "#facc15", "#16a34a", "#1285ed", "#9333ea", "#18181b", "#ffffff"];

export default function SketchDialog({ sourceId, map, fromEditor, prompt, setPrompt, disabled, save, close }: {
  sourceId?: string;
  map?: SketchMap;
  fromEditor?: boolean;
  prompt: string;
  setPrompt: (text: string) => void;
  disabled: boolean;
  save: (result: SketchResult) => Promise<void>;
  close: () => void;
}) {
  const { t } = useTranslation();
  const dialog = useRef<HTMLDialogElement>(null);
  const host = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const [board, setBoard] = useState<Drawing>();
  const [source, setSource] = useState(map);
  const [picker, setPicker] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [cursor, setCursor] = useState("");
  const [, refresh] = useState(0);
  const [confirm, setConfirm] = useState(false);
  const [initial] = useState({ sourceId, map, fromEditor });
  const region = board?.sheet.region;
  const selected = board?.canvas.getActiveObjects() ?? [];
  const locked = busy || board?.loading;

  async function run(action: () => Promise<void>, mapAction = false) {
    setBusy(true);
    setError("");
    try { await action(); }
    catch (reason) {
      setError(String(reason).includes("sketch_map_changed") ? t("sketch.changed")
        : mapAction ? t("sketch.noMap") : String(reason instanceof Error ? reason.message : reason));
    } finally { setBusy(false); }
  }

  useEffect(() => {
    const modal = dialog.current!;
    modal.showModal();
    const target = host.current!;
    const element = document.createElement("canvas");
    target.replaceChildren(element);
    const drawing = new Drawing(element, target, () => refresh((n) => n + 1), setCursor);
    setBoard(drawing);
    let live = true;
    if (initial.sourceId) {
      void run(async () => {
        const sketch = await sketchStore(initial.sourceId!);
        if (!live) return;
        if (!sketch) throw new Error(t("sketch.missing"));
        await drawing.restore(sketch, true);
        drawing.use("select");
      });
    } else if (initial.fromEditor && initial.map) {
      const editor = initial.map;
      const cells = editor.cells;
      const bounds = cells && selectionBounds(cells);
      if (bounds && cells) {
        void run(async () => {
          const sheet = await mapSheet(editor, {
            key: editor.key, bounds, rows: cellsToRows(cells),
            layers: editor.layers?.length ? editor.layers : layerNames.slice(0, 5),
          });
          if (live) await drawing.background(sheet);
        }, true);
      } else setPicker(true);
    }
    return () => { live = false; drawing.dispose(); modal.close(); };
  }, [initial]);

  function pick(region: Region, preserve = false) {
    void run(async () => {
      const current = source ?? await savedMap();
      const sheet = await mapSheet(current, region);
      setSource(current);
      await board!.background(sheet, preserve);
      setPicker(false);
    }, true);
  }

  function image(file?: File) {
    if (!board || !file || locked) return;
    void run(() => board.image(file));
  }

  function dismiss() {
    if (locked) return;
    if (picker) { setPicker(false); setError(""); return; }
    if (board && board.past.length > 1 && !confirm) setConfirm(true);
    else close();
  }

  function keydown(e: KeyboardEvent<HTMLDialogElement>) {
    e.stopPropagation();
    const target = e.target as HTMLElement;
    if (!board || locked || picker || target.matches("input, textarea, select") || e.nativeEvent.isComposing) return;
    const key = e.key.toLowerCase();
    if (e.ctrlKey || e.metaKey) {
      if (key === "z" || key === "y") void run(() => board.history(key === "y" || e.shiftKey));
      else if (key === "d") void board.action("copy");
      else if (key === "a") void board.action("all");
      else if (key === "g") void board.action(e.shiftKey ? "ungroup" : "group");
      else return;
    } else if (key === "delete" || key === "backspace") void board.action("delete");
    else if (shortcuts[key]) board.use(shortcuts[key]);
    else return;
    e.preventDefault();
  }

  function iconButton(name: string, Icon: LucideIcon, click: () => void, off = false, active?: boolean) {
    const shortcut = Object.keys(shortcuts).find((key) => shortcuts[key] === name);
    const label = t("sketch." + name);
    return <button key={name} aria-pressed={active} title={label + (shortcut ? " (" + shortcut.toUpperCase() + ")" : "")}
      aria-label={label} disabled={off || locked} onClick={click}><Icon /></button>;
  }

  const active = board?.canvas.getActiveObject();
  const style = board?.style;
  return <dialog ref={dialog} className="sk-dialog" aria-label={t("sketch.title")}
    onKeyDown={keydown} onCancel={(e) => { e.preventDefault(); dismiss(); }}
    onPaste={(e) => {
      e.stopPropagation();
      const file = Array.from(e.clipboardData.files).find((f) => f.type.startsWith("image/"));
      if (file && !picker) { e.preventDefault(); image(file); }
    }}
    onDragOver={(e) => { e.preventDefault(); e.stopPropagation(); }}
    onDrop={(e) => {
      e.preventDefault(); e.stopPropagation();
      if (!picker) image(Array.from(e.dataTransfer.files).find((f) => f.type.startsWith("image/")));
    }}>
    <header>
      <strong>{t(picker ? "sketch.map" : "sketch.title")}</strong>
      {!picker && board && <>
        <button disabled={locked} onClick={() => void run(async () => {
          setSource(map ?? await savedMap());
          setPicker(true);
        }, true)}><Map />{t("sketch.map")}</button>
        <button disabled={locked} title="Ctrl+V" onClick={() => input.current?.click()}>
          <ImagePlus />{t("sketch.image")}
        </button>
        <input type="file" hidden ref={input} accept="image/png,image/jpeg,image/webp,image/gif"
          onChange={(e) => { image(e.target.files?.[0]); e.target.value = ""; }} />
        <button disabled={locked} onClick={() => void run(() => board.background(blank))}>{t("sketch.blank")}</button>
        {iconButton("undo", Undo2, () => void run(() => board.history()), board.past.length < 2)}
        {iconButton("redo", Redo2, () => void run(() => board.history(true)), !board.future.length)}
      </>}
      <div className="flex-1" />
      {locked && <span role="status">{t("sketch.loading")}</span>}
      {iconButton("close", X, dismiss)}
    </header>
    {error && <div className="sk-alert" role="alert">{error}<button onClick={() => setError("")}><X /></button></div>}
    {confirm && <div className="sk-alert">
      {t("sketch.discard")}
      <button onClick={() => setConfirm(false)}>{t("sketch.continue")}</button>
      <button onClick={close}>{t("sketch.close")}</button>
    </div>}
    {picker && source && <MapPicker map={source} onPick={pick} busy={busy} cancel={dismiss} />}
    <div className="sk-editor" hidden={picker}>
      {board && <div className="sk-tools">
        {tools.map((name) => iconButton(name, icons[name], () => board.use(name), false, board.tool === name))}
      </div>}
      <div className="sk-work">
        {board && style && <aside>
          <strong>{t("sketch." + board.tool)}</strong>
          <div className="sk-colors">
            {colors.map((color) => <button key={color} aria-label={color}
              style={{ backgroundColor: color }} aria-pressed={style.color === color}
              onClick={() => board.styleChange({ color })} />)}
          </div>
          <label>{t("sketch.color")}<input type="color" value={style.color}
            onChange={(e) => board.styleChange({ color: e.target.value })} /></label>
          {(["width", "opacity", "size"] as const).map((key) => (
            <label className="sk-slider" key={key}>{t("sketch." + key)}
              <span>{key === "opacity" ? Math.round(style.opacity * 100) + "%" : style[key]}</span>
              <input type="range" min={key === "opacity" ? .1 : key === "size" ? 10 : 1}
                max={key === "opacity" ? 1 : key === "size" ? 96 : 24}
                step={key === "opacity" ? .05 : 1} value={style[key]}
                onChange={(e) => board.styleChange({ [key]: Number(e.target.value) })} />
            </label>
          ))}
          {(["fill", "dash"] as const).map((key) => <label key={key}>
            <input type="checkbox" checked={style[key]} onChange={() => board.styleChange({ [key]: !style[key] })} />
            {t("sketch." + key)}</label>)}
          {!!selected.length && <div className="sk-actions">
            {iconButton("copy", Copy, () => void board.action("copy"))}
            {iconButton("delete", Trash2, () => void board.action("delete"))}
            {iconButton("front", BringToFront, () => void board.action("front"))}
            {iconButton("backward", SendToBack, () => void board.action("back"))}
            {selected.length > 1 && <>
              {iconButton("group", GroupIcon, () => void board.action("group"))}
              {iconButton("alignX", AlignStartVertical, () => void board.action("alignX"))}
              {iconButton("alignY", AlignStartHorizontal, () => void board.action("alignY"))}
            </>}
            {selected.length === 1 && active instanceof Group &&
              iconButton("ungroup", Ungroup, () => void board.action("ungroup"))}
          </div>}
          <strong>{t("sketch.eud")}</strong>
          {(["grid", "snap", "coordinates"] as const).map((name) => <label key={name}>
            <input type="checkbox" checked={board[name]} onChange={() => {
              board[name] = !board[name]; board.canvas.requestRenderAll(); board.record();
            }} />{t("sketch." + name)}</label>)}
          {region && <>
            <strong>{t("sketch.layers")}</strong>
            <fieldset disabled={locked}><LayerPicker layers={region.layers} change={(layers) => pick({ ...region, layers }, true)} /></fieldset>
          </>}
          <p>{t("sketch.hint")}</p>
        </aside>}
        <div className="sk-stage">
          <div ref={host} className="absolute inset-0" />
          {board && <div className="sk-zoom">
            {iconButton("minus", Minus, () => board.zoom(.8))}
            <span>{Math.round(board.canvas.getZoom() * 100)}%</span>
            {iconButton("plus", Plus, () => board.zoom(1.25))}
            {iconButton("fit", Focus, () => board.fit())}
          </div>}
          {cursor && <output>{cursor}</output>}
        </div>
      </div>
      <footer>
        <textarea rows={2} aria-label={t("sketch.prompt")} value={prompt}
          placeholder={t("sketch.prompt")} onChange={(e) => setPrompt(e.target.value)} />
        {disabled && <span>{t("sketch.unavailable")}</span>}
        <button className="sk-primary" disabled={!board || disabled || locked || (!board.sheet.image && !board.canvas.size())}
          onClick={() => void run(async () => {
            const text = board!.canvas.getActiveObject();
            if (text instanceof IText) text.exitEditing();
            await save(await board!.export());
          })}>
          {sourceId ? <Check /> : <Paperclip />}{t("sketch.attach")}
        </button>
      </footer>
    </div>
  </dialog>;
}

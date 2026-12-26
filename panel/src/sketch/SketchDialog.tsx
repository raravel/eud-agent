import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { IText } from "fabric";
import {
  Check, FilePlus2, Focus, ImagePlus, Map, Minus, PencilRuler, Plus, Redo2, Undo2, X,
} from "lucide-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent,
  AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Separator } from "@/components/ui/separator";
import { Spinner } from "@/components/ui/spinner";
import { TooltipProvider } from "@/components/ui/tooltip";
import { cellsToRows, selectionBounds } from "@/map/selectionMask";
import { Drawing } from "./drawing";
import { blank, layerNames, sketchStore, type Region, type SketchMap } from "./model";
import { savedMap, mapSheet } from "./maps";
import { LayerPicker, MapPicker } from "./MapPicker";
import { DrawingTools, GridOptions, IconButton, Properties, shortcuts } from "./SketchControls";
import type { SketchResult } from "./SketchButton";

export default function SketchDialog({ sourceId, map, fromEditor, disabled, save, close, focusComposer }: {
  focusComposer: () => void;
  sourceId?: string;
  map?: SketchMap;
  fromEditor?: boolean;
  disabled: boolean;
  save: (result: SketchResult) => Promise<void>;
  close: () => void;
}) {
  const { t } = useTranslation();
  const [target, setTarget] = useState<HTMLDivElement | null>(null);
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
    if (!target) return;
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
    return () => { live = false; drawing.dispose(); };
  }, [initial, target]);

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

  function keydown(e: KeyboardEvent<HTMLDivElement>) {
    e.stopPropagation();
    const target = e.target as HTMLElement;
    if (!board || locked || picker || confirm || target.closest("input, textarea, [data-slot=popover-content], [role=slider]") || e.nativeEvent.isComposing) return;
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

  async function finish() {
    if (!board) return;
    const text = board.canvas.getActiveObject();
    if (text instanceof IText) text.exitEditing();
    await save(await board.export());
  }

  return (
    <TooltipProvider delayDuration={300}>
      <Dialog open onOpenChange={(open) => { if (!open) dismiss(); }}>
        <DialogContent showCloseButton={false}
          className="flex h-[96dvh] max-h-[1200px] w-[97vw] max-w-none flex-col gap-0 overflow-hidden rounded-xl p-0 motion-reduce:animate-none sm:max-w-[1680px]"
          onKeyDown={keydown}
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            if (event.currentTarget instanceof HTMLElement) event.currentTarget.focus();
          }}
          onCloseAutoFocus={(event) => { event.preventDefault(); focusComposer(); }}
          onPaste={(event) => {
            event.stopPropagation();
            const file = Array.from(event.clipboardData.files).find((f) => f.type.startsWith("image/"));
            if (file && !picker) { event.preventDefault(); image(file); }
          }}
          onDragOver={(event) => { event.preventDefault(); event.stopPropagation(); }}
          onDrop={(event) => {
            event.preventDefault();
            event.stopPropagation();
            if (!picker) image(Array.from(event.dataTransfer.files).find((f) => f.type.startsWith("image/")));
          }}
        >
          <DialogDescription className="sr-only">{t(picker ? "sketch.drag" : "sketch.hint")}</DialogDescription>
          {error && (
            <Alert variant="destructive" className="flex items-center justify-between rounded-none py-1">
              <AlertDescription>{error}</AlertDescription>
              <IconButton name="close" icon={X} onClick={() => setError("")} />
            </Alert>
          )}
          {picker && source && <MapPicker map={source} onPick={pick} busy={busy} cancel={dismiss} />}
          <div className={picker ? "hidden" : "flex min-h-0 flex-1 flex-col"}>
            <header className="flex flex-wrap items-center gap-1 border-b px-3 py-2">
              {!picker && <DialogTitle className="mr-2 flex items-center gap-2 text-sm font-semibold">
                <PencilRuler className="size-4 text-primary" />
                <span className="hidden sm:inline">{t("sketch.title")}</span>
                <span className="sr-only sm:hidden">{t("sketch.title")}</span>
              </DialogTitle>}
              <Separator orientation="vertical" className="mr-1 data-[orientation=vertical]:h-5" />
              <Button size="sm" variant="secondary" disabled={locked || !board}
                onClick={() => void run(async () => {
                  setSource(map ?? await savedMap());
                  setPicker(true);
                }, true)}>
                <Map className="text-primary" />{t("sketch.map")}
              </Button>
              <Button size="sm" variant="ghost" disabled={locked || !board} onClick={() => input.current?.click()}>
                <ImagePlus />{t("sketch.image")}
              </Button>
              <Input type="file" className="hidden" ref={input} accept="image/png,image/jpeg,image/webp,image/gif"
                onChange={(e) => { image(e.target.files?.[0]); e.target.value = ""; }} />
              <Button size="sm" variant="ghost" disabled={locked || !board}
                onClick={() => void run(() => board!.background(blank))}>
                <FilePlus2 />{t("sketch.blank")}
              </Button>
              <div className="ml-auto flex items-center gap-1">
                {locked && <Spinner aria-label={t("sketch.loading")} />}
                <IconButton name="undo" icon={Undo2} shortcut="Ctrl Z" disabled={locked || !board || board.past.length < 2}
                  onClick={() => void run(() => board!.history())} />
                <IconButton name="redo" icon={Redo2} shortcut="Ctrl Shift Z" disabled={locked || !board?.future.length}
                  onClick={() => void run(() => board!.history(true))} />
                <Separator orientation="vertical" className="mx-2 data-[orientation=vertical]:h-5" />
                <Button size="sm" disabled={!board || disabled || locked || (!board.sheet.image && !board.canvas.size())}
                  onClick={() => void run(finish)}>
                  <Check />{t("sketch.done")}
                </Button>
                <IconButton name="close" icon={X} disabled={locked} onClick={dismiss} />
              </div>
            </header>
            {board && <DrawingTools board={board} disabled={!!locked} />}
            <div className="relative min-h-0 flex-1 bg-muted">
              <div ref={setTarget} className="absolute inset-0" />
            </div>
            {board && <>
              <div className="flex min-h-12 flex-wrap items-center gap-x-3 gap-y-1 border-t px-3 py-1.5">
                <Properties board={board} disabled={!!locked} />
                <div className="ml-auto flex items-center gap-1">
                  {region && <LayerPicker layers={region.layers} disabled={!!locked}
                    change={(layers) => pick({ ...region, layers }, true)} />}
                  <GridOptions board={board} />
                  <Separator orientation="vertical" className="mx-1 data-[orientation=vertical]:h-5" />
                  <IconButton name="minus" icon={Minus} onClick={() => board.zoom(.8)} />
                  <span className="min-w-10 text-center text-xs tabular-nums">{Math.round(board.canvas.getZoom() * 100)}%</span>
                  <IconButton name="plus" icon={Plus} onClick={() => board.zoom(1.25)} />
                  <IconButton name="fit" icon={Focus} onClick={() => board.fit()} />
                </div>
              </div>
              <div className="flex h-7 shrink-0 items-center gap-3 border-t bg-muted/40 px-4 text-[11px] text-muted-foreground">
                <span className="shrink-0 tabular-nums">{board.sheet.width} × {board.sheet.height} px</span>
                <span className="truncate">{t(disabled ? "sketch.unavailable" : "sketch.hint")}</span>
                <output className="ml-auto shrink-0 tabular-nums">{cursor}</output>
              </div>
            </>}
          </div>
          <AlertDialog open={confirm} onOpenChange={setConfirm}>
            <AlertDialogContent>
              <AlertDialogHeader>
                <AlertDialogTitle>{t("sketch.discardTitle")}</AlertDialogTitle>
                <AlertDialogDescription>{t("sketch.discard")}</AlertDialogDescription>
              </AlertDialogHeader>
              <AlertDialogFooter>
                <AlertDialogCancel>{t("sketch.continue")}</AlertDialogCancel>
                <AlertDialogAction variant="destructive" onClick={close}>{t("sketch.close")}</AlertDialogAction>
              </AlertDialogFooter>
            </AlertDialogContent>
          </AlertDialog>
        </DialogContent>
      </Dialog>
    </TooltipProvider>
  );
}

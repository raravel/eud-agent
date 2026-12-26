import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowLeft, Check, ChevronDown, ChevronsUpDown, Fullscreen, Hand,
  Lasso, Layers, MapPin, Scan, SquareDashed,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Command, CommandEmpty, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { DialogTitle } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Separator } from "@/components/ui/separator";
import { Spinner } from "@/components/ui/spinner";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { MapCanvas } from "@/map/MapCanvas";
import { cellsToRows, selectionBounds, type TilePoint } from "@/map/selectionMask";
import type { MapLayer, TileRect } from "@/map/mapProtocol";
import { layerNames, tileBounds, type Region, type SketchMap } from "./model";

export function LayerPicker({ layers, change, disabled }: {
  layers: MapLayer[];
  change: (layers: MapLayer[]) => void;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button type="button" variant="outline" size="sm" aria-label={t("sketch.layers")}>
          <Layers /><span className="hidden sm:inline">{t("sketch.layers")}</span>
          <Badge variant="secondary" className="h-5 px-1.5 tabular-nums">{layers.length}</Badge>
          <ChevronDown className="size-3" />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-48 p-1">
        <ScrollArea className="h-[min(13.5rem,60dvh)]">
          {layerNames.map((layer) => (
            <Label key={layer} className="h-9 cursor-pointer gap-3 rounded-sm px-3 hover:bg-accent">
              <Checkbox aria-label={t("sketch." + layer)} checked={layers.includes(layer)}
                disabled={disabled || (layers.length === 1 && layers[0] === layer)}
                onCheckedChange={(checked) => change(checked === true
                  ? [...layers, layer] : layers.filter((item) => item !== layer))} />
              {t("sketch." + layer)}
            </Label>
          ))}
        </ScrollArea>
      </PopoverContent>
    </Popover>
  );
}

export function MapPicker({ map, onPick, cancel, busy }: {
  map: SketchMap;
  onPick: (region: Region) => void;
  cancel: () => void;
  busy: boolean;
}) {
  const { t } = useTranslation();
  const [layers, setLayers] = useState<MapLayer[]>(map.layers?.length ? map.layers : layerNames.slice(0, 5));
  const [cells, setCells] = useState(map.cells ?? new Set<string>());
  const [mode, setMode] = useState<"rectangle" | "free" | "pan">("rectangle");
  const [viewport, setViewport] = useState<TileRect | null>(null);
  const [cursor, setCursor] = useState<TilePoint | null>(null);
  const [focus, setFocus] = useState<{ bounds: TileRect; sequence: number }>();
  const [fixed, setFixed] = useState<TileRect | null>(null);
  const [locationOpen, setLocationOpen] = useState(false);
  const [locationName, setLocationName] = useState("");
  const selected = useMemo(() => selectionBounds(cells), [cells]);
  const objects = useMemo(() => map.locations.map((location) => ({ location })), [map.locations]);
  const bounds = fixed ?? selected;
  const full = { left: 0, top: 0, right: map.width, bottom: map.height };

  function choose(rect: TileRect | null, center = true) {
    if (!rect) return;
    const next = tileBounds(rect, map);
    setLocationName("");
    setFixed(next);
    setCells(new Set());
    if (center && next) setFocus({ bounds: next, sequence: Date.now() });
  }

  const highlight = useMemo(() => {
    if (!fixed) return cells;
    const points = new Set<string>();
    for (let y = fixed.top; y < fixed.bottom; y++) {
      for (let x = fixed.left; x < fixed.right; x++) points.add(x + "," + y);
    }
    return points;
  }, [fixed, cells]);

  function importArea() {
    const rect = bounds ?? full;
    const masked = !fixed && cells.size > 0 &&
      cells.size < (rect.right - rect.left) * (rect.bottom - rect.top);
    onPick({ key: map.key, bounds: rect, layers, rows: masked ? cellsToRows(cells) : undefined });
  }

  return <>
    <header className="flex flex-wrap items-center gap-2 border-b px-3 py-2">
      <Button variant="ghost" size="sm" disabled={busy} onClick={cancel}>
        <ArrowLeft />{t("sketch.back")}
      </Button>
      <Separator orientation="vertical" className="mx-1 data-[orientation=vertical]:h-5" />
      <DialogTitle className="text-sm font-semibold">{t("sketch.map")}</DialogTitle>
      <Badge variant="secondary" className="tabular-nums">{map.width} × {map.height}</Badge>
      <div className="ml-auto flex items-center gap-2">
        <LayerPicker layers={layers} change={setLayers} disabled={busy} />
        <Button size="sm" disabled={busy} onClick={importArea}>
          {busy ? <Spinner /> : <Check />}{t(bounds ? "sketch.take" : "sketch.takeFull")}
        </Button>
      </div>
    </header>
    <div className="flex flex-wrap items-center justify-center gap-1.5 border-b bg-card px-3 py-2">
      <ToggleGroup type="single" size="sm" spacing={1} value={mode} aria-label={t("sketch.area")}
        onValueChange={(next) => { if (next) setMode(next as typeof mode); }}>
        {([["rectangle", SquareDashed], ["free", Lasso], ["pan", Hand]] as const).map(([id, Icon]) =>
          <ToggleGroupItem key={id} value={id}
            className="gap-1.5 px-2 data-[state=on]:bg-primary/15 data-[state=on]:text-primary">
            <Icon />{t("sketch." + id)}
          </ToggleGroupItem>)}
      </ToggleGroup>
      <Separator orientation="vertical" className="mx-1 data-[orientation=vertical]:h-5" />
      <Button variant="ghost" size="sm" onClick={() => choose(full)}><Fullscreen />{t("sketch.full")}</Button>
      <Button variant="ghost" size="sm" disabled={!viewport} onClick={() => choose(viewport, false)}>
        <Scan />{t("sketch.visible")}
      </Button>
      {map.viewport && <Button size="sm" variant="ghost" onClick={() => choose(map.viewport!)}>
        {t("sketch.editorView")}
      </Button>}
      <Popover open={locationOpen} onOpenChange={setLocationOpen}>
        <PopoverTrigger asChild>
          <Button variant="outline" size="sm" role="combobox" aria-expanded={locationOpen}
            aria-label={t("sketch.location")} className="max-w-52 justify-between">
            <MapPin /><span className="truncate">{locationName || t("sketch.location")}</span>
            <ChevronsUpDown className="size-3.5 text-muted-foreground" />
          </Button>
        </PopoverTrigger>
        <PopoverContent align="end" className="w-72 p-0">
          <Command>
            <CommandInput placeholder={t("sketch.location")} />
            <CommandList className="max-h-[min(18rem,50dvh)]">
              <CommandEmpty>{t("sketch.noLocation")}</CommandEmpty>
              {map.locations.map((loc) => {
                const name = "#" + loc.id + " " + loc.name;
                return <CommandItem key={loc.id} value={name} onSelect={() => {
                  choose({ left: loc.left / 32, top: loc.top / 32, right: loc.right / 32, bottom: loc.bottom / 32 });
                  setLocationName(name);
                  setLocationOpen(false);
                }}>
                  <span className="truncate">{name}</span>
                  {name === locationName && <Check className="ml-auto" />}
                </CommandItem>;
              })}
            </CommandList>
          </Command>
        </PopoverContent>
      </Popover>
    </div>
    <div className="min-h-0 min-w-0 flex-1">
        <MapCanvas width={map.width} height={map.height} ariaLabel={t("sketch.map")} closeFreeSelection
          renderSource={map} view="original" layers={layers} selections={[]}
          selectionShape={mode === "free" ? "free" : "rectangle"} selectionOperation="replace"
          activeCells={highlight} interactionMode={mode === "pan" ? "pan" : "select"}
          objects={objects} diffRows={[]} diffMarkers={[]} focusTarget={focus}
          onActiveCells={(next) => { setLocationName(""); setFixed(null); setCells(next); }}
          onCursor={setCursor} onViewportChange={setViewport}
          onObjectSelect={() => {}} onSelectionAnchor={() => {}} onZoom={() => {}} />
    </div>
    <footer className="flex min-h-10 items-center gap-3 border-t px-4 text-xs text-muted-foreground">
      {bounds ? <>
        <Badge variant="secondary">{t("sketch.area")}</Badge>
        <span className="tabular-nums text-foreground">
          {bounds.left}, {bounds.top} · {bounds.right - bounds.left} × {bounds.bottom - bounds.top}
        </span>
      </> : <span>{t("sketch.drag")}</span>}
      <span className="ml-auto hidden lg:inline">{t("sketch.navigation")}</span>
      {cursor && <output className="tabular-nums">{cursor.x}, {cursor.y}</output>}
    </footer>
  </>;
}

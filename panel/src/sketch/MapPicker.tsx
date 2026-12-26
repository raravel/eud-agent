import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Hand, Lasso, Scan, SquareDashed, Fullscreen } from "lucide-react";
import { MapCanvas } from "@/map/MapCanvas";
import { cellsToRows, selectionBounds, type TilePoint } from "@/map/selectionMask";
import type { MapLayer, TileRect } from "@/map/mapProtocol";
import { layerNames, tileBounds, type Region, type SketchMap } from "./model";

export function LayerPicker({ layers, change }: {
  layers: MapLayer[];
  change: (layers: MapLayer[]) => void;
}) {
  const { t } = useTranslation();
  return <div className="sk-layers">{layerNames.map((layer) => (
    <label key={layer}>
      <input type="checkbox" checked={layers.includes(layer)}
        disabled={layers.length === 1 && layers[0] === layer}
        onChange={(event) => change(event.target.checked
          ? [...layers, layer] : layers.filter((item) => item !== layer))} />
      {t("sketch." + layer)}
    </label>
  ))}</div>;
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
  const selected = useMemo(() => selectionBounds(cells), [cells]);
  const objects = useMemo(() => map.locations.map((location) => ({ location })), [map.locations]);
  const bounds = fixed ?? selected;
  const full = { left: 0, top: 0, right: map.width, bottom: map.height };

  function choose(rect: TileRect | null, center = true) {
    if (!rect) return;
    const next = tileBounds(rect, map);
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

  return <>
    <div className="sk-tools">
      {([["rectangle", SquareDashed], ["free", Lasso], ["pan", Hand]] as const).map(([id, Icon]) =>
        <button key={id} aria-pressed={mode === id} onClick={() => setMode(id)}>
          <Icon />{t("sketch." + id)}
        </button>)}
      <button onClick={() => choose(full)}><Fullscreen />{t("sketch.full")}</button>
      <button disabled={!viewport} onClick={() => choose(viewport, false)}><Scan />{t("sketch.visible")}</button>
      {map.viewport && <button onClick={() => choose(map.viewport!)}>{t("sketch.editorView")}</button>}
      <select aria-label={t("sketch.location")} value="" onChange={(e) => {
        const loc = map.locations.find((l) => String(l.id) === e.target.value);
        if (loc) choose({ left: loc.left / 32, top: loc.top / 32, right: loc.right / 32, bottom: loc.bottom / 32 });
      }}>
        <option value="" disabled>{t("sketch.location")}</option>
        {map.locations.map((loc) => <option key={loc.id} value={loc.id}>#{loc.id} {loc.name}</option>)}
      </select>
    </div>
    <div className="sk-work">
      <aside>
        <strong>{t("sketch.layers")}</strong>
        <LayerPicker layers={layers} change={setLayers} />
        <strong>{t("sketch.area")}</strong>
        <p>{bounds ? [bounds.left, bounds.top].join(", ") + " · " + (bounds.right - bounds.left) + " × " + (bounds.bottom - bounds.top) : t("sketch.drag")}</p>
        <p>{t("sketch.navigation")}</p>
      </aside>
      <div className="min-h-0 min-w-0 flex-1">
        <MapCanvas width={map.width} height={map.height} ariaLabel={t("sketch.map")} closeFreeSelection
          renderSource={map} view="original" layers={layers} selections={[]}
          selectionShape={mode === "free" ? "free" : "rectangle"} selectionOperation="replace"
          activeCells={highlight} interactionMode={mode === "pan" ? "pan" : "select"}
          objects={objects} diffRows={[]} diffMarkers={[]} focusTarget={focus}
          onActiveCells={(next) => { setFixed(null); setCells(next); }}
          onCursor={setCursor} onViewportChange={setViewport}
          onObjectSelect={() => {}} onSelectionAnchor={() => {}} onZoom={() => {}} />
      </div>
    </div>
    <footer>
      <span>{map.width} × {map.height} · {cursor && [cursor.x, cursor.y].join(", ")}</span>
      <button onClick={cancel}>{t("sketch.back")}</button>
      <button className="sk-primary" disabled={busy} onClick={() => {
        const rect = bounds ?? full;
        const masked = !fixed && cells.size > 0 &&
          cells.size < (rect.right - rect.left) * (rect.bottom - rect.top);
        onPick({ key: map.key, bounds: rect, layers, rows: masked ? cellsToRows(cells) : undefined });
      }}>{t(bounds ? "sketch.take" : "sketch.takeFull")}</button>
    </footer>
  </>;
}

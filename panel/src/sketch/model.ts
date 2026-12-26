import type { ChatAttachment } from "@/lib/protocol";
import type { MapLayer, MapLocation, MapRenderSource, RowSpan, TileRect } from "@/map/mapProtocol";

export interface SketchMap extends MapRenderSource {
  width: number;
  height: number;
  locations: MapLocation[];
  viewport?: TileRect | null;
  cells?: Set<string>;
  layers?: MapLayer[];
}

export interface Region {
  key: string;
  bounds: TileRect;
  rows?: RowSpan[];
  layers: MapLayer[];
}

export interface Sheet {
  width: number;
  height: number;
  image?: string;
  region?: Region;
}

export interface Sketch {
  sheet: Sheet;
  objects: object[];
  grid: boolean;
  snap: boolean;
  coordinates: boolean;
}

export const blank: Sheet = { width: 1280, height: 800 };
export const layerNames: MapLayer[] = ["terrain", "doodads", "sprites", "units", "buildings", "locations"];

export function tileBounds(rect: TileRect, map: Pick<SketchMap, "width" | "height">): TileRect | null {
  const left = Math.max(0, Math.floor(Math.min(rect.left, rect.right)));
  const top = Math.max(0, Math.floor(Math.min(rect.top, rect.bottom)));
  const right = Math.min(map.width, Math.ceil(Math.max(rect.left, rect.right)));
  const bottom = Math.min(map.height, Math.ceil(Math.max(rect.top, rect.bottom)));
  return right > left && bottom > top ? { left, top, right, bottom } : null;
}

export function mapPoint(sheet: Sheet, point: { x: number; y: number }) {
  const { left = 0, top = 0 } = sheet.region?.bounds ?? {};
  return [Math.round(point.x + left * 32), Math.round(point.y + top * 32)];
}

export function withSketchNotes(text: string, attachments: ChatAttachment[]) {
  const notes = attachments.flatMap((file, i) =>
    file.sketchNote ? ["[Sketch " + (i + 1) + " · " + file.name + "] " + file.sketchNote] : []);
  return [text, ...notes].filter(Boolean).join("\n\n");
}

export function sketchStore(id: string, sketch?: Sketch): Promise<Sketch | undefined> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open("eud-sketches", 1);
    open.onupgradeneeded = () => open.result.createObjectStore("sources");
    open.onerror = () => reject(open.error);
    open.onsuccess = () => {
      const db = open.result;
      const tx = db.transaction("sources", sketch ? "readwrite" : "readonly");
      const store = tx.objectStore("sources");
      const req = sketch ? store.put(sketch, id) : store.get(id);
      tx.oncomplete = () => resolve(sketch ?? req.result);
      tx.onabort = () => reject(tx.error);
      db.close();
    };
  });
}

export function dataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

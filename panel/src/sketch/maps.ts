import { invoke } from "@/lib/transport";
import { binaryBytes, pngBlob } from "@/map/mapProtocol";
import { dataUrl, type Region, type Sheet, type SketchMap } from "./model";

export async function savedMap(): Promise<SketchMap> {
  const info = await invoke<Omit<SketchMap, "render">>("sketch_map_info");
  return {
    ...info,
    async render(crop) {
      const bytes = await invoke("sketch_map_render", { command: { ...crop, key: info.key } });
      return pngBlob(binaryBytes(bytes));
    },
  };
}

export async function mapSheet(map: SketchMap, region: Region): Promise<Sheet> {
  if (region.key !== map.key) throw new Error("sketch_map_changed");
  const { left, top, right, bottom } = region.bounds;
  const width = right - left;
  const height = bottom - top;
  const scale = [1, 2, 4, 8].find((s) => Math.max(width, height) * 32 / s <= 3072) ?? 8;
  const png = await map.render({ x: left, y: top, width, height, scale, layers: region.layers });
  let image: string;
  if (region.rows || region.layers.includes("locations")) {
    const bitmap = await createImageBitmap(png);
    const mask = document.createElement("canvas");
    mask.width = bitmap.width;
    mask.height = bitmap.height;
    const ctx = mask.getContext("2d")!;
    const tile = 32 / scale;
    ctx.beginPath();
    for (const row of region.rows ?? []) {
      for (const [start, end] of row.spans) {
        ctx.rect((start - left) * tile, (row.y - top) * tile, (end - start) * tile, tile);
      }
    }
    if (region.rows) ctx.clip();
    ctx.drawImage(bitmap, 0, 0);
    bitmap.close();
    if (region.layers.includes("locations")) {
      ctx.strokeStyle = "#22d3ee";
      ctx.lineWidth = 1.5;
      ctx.font = "600 13px system-ui";
      for (const loc of map.locations) {
        const x = Math.min(loc.left, loc.right) / scale - left * tile;
        const y = Math.min(loc.top, loc.bottom) / scale - top * tile;
        const w = Math.abs(loc.left - loc.right) / scale;
        const h = Math.abs(loc.top - loc.bottom) / scale;
        if (x >= mask.width || y >= mask.height || x + w <= 0 || y + h <= 0) continue;
        ctx.strokeRect(x, y, w, h);
        const name = "#" + loc.id + " " + loc.name;
        ctx.fillStyle = "#082f49ce";
        ctx.fillRect(x, y, ctx.measureText(name).width + 8, 20);
        ctx.fillStyle = "#cffafe";
        ctx.fillText(name, x + 4, y + 15);
      }
    }
    image = mask.toDataURL();
  } else {
    image = await dataUrl(png);
  }
  return { image, region, width: width * 32, height: height * 32 };
}

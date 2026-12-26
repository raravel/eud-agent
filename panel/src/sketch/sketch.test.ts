import { describe, it, expect, vi } from "vitest";
import { Path } from "fabric";
import { describe as describeMarks } from "./drawing";
import { mapSheet, savedMap } from "./maps";
import { blank, tileBounds, withSketchNotes, type Region, type SketchMap } from "./model";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@/lib/transport", () => ({ invoke }));

const region: Region = {
  key: "abc",
  layers: ["terrain", "units"],
  bounds: { left: 10, top: 20, right: 110, bottom: 120 },
};

describe("sketch map import", () => {
  it("reads the current project without opening or bootstrapping a Map session", async () => {
    invoke.mockResolvedValueOnce({ key: "abc", width: 128, height: 128, locations: [] })
      .mockResolvedValueOnce(new Uint8Array([1, 2, 3]));
    const source = await savedMap();
    const sheet = await mapSheet(source, region);
    expect(invoke.mock.calls).toEqual([
      ["sketch_map_info"],
      ["sketch_map_render", { command: {
        key: "abc", x: 10, y: 20, width: 100, height: 100, scale: 2, layers: region.layers,
      } }],
    ]);
    expect([sheet.width, sheet.height]).toEqual([3200, 3200]);
  });

  it("rejects layer changes on a different map revision before reading pixels", async () => {
    const source: SketchMap = { key: "other", width: 128, height: 128, locations: [], render: vi.fn() };
    await expect(mapSheet(source, region)).rejects.toThrow("sketch_map_changed");
    expect(source.render).not.toHaveBeenCalled();
  });

  it("rounds a viewport outward and clips inverted locations to the map", () => {
    const map = { width: 128, height: 64 };
    expect(tileBounds({ left: 134, top: 28.1, right: 20.6, bottom: -1 }, map))
      .toEqual({ left: 20, top: 0, right: 128, bottom: 29 });
    expect(tileBounds({ left: 132, top: 1, right: 140, bottom: 4 }, map)).toBeNull();
  });

  it("sends transformed arrow endpoints in original map pixels only for map sheets", () => {
    const arrow = new Path("M 0 0 L 20 0", { left: 100, top: 80, angle: 90, scaleX: 2 });
    arrow.set({ mark: "arrow", endpoints: [[-10, 0], [10, 0]] });
    expect(describeMarks(blank, [arrow])).toBeUndefined();
    const note = describeMarks({ ...blank, region }, [arrow])!;
    expect(JSON.parse(note).marks[0].endpoints).toEqual([[420, 700], [420, 740]]);
    const file = { id: "1", name: "Sketch.png", kind: "image" as const, mime: "image/png", size: 12 };
    expect(withSketchNotes("go", [file])).toBe("go");
    expect(withSketchNotes("go", [{ ...file, sketchNote: note }])).toContain(note);
  });
});

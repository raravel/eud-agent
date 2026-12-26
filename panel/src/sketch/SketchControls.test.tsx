import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { Dialog } from "@/components/ui/dialog";
import { TooltipProvider } from "@/components/ui/tooltip";
import type { Drawing, Tool } from "./drawing";
import { DrawingTools, Properties } from "./SketchControls";
import { MapPicker } from "./MapPicker";

vi.mock("@/map/MapCanvas", () => ({ MapCanvas: () => null }));

function drawing(tool: Tool) {
  return {
    tool,
    use: vi.fn(),
    style: { color: "#e83f52", width: 4, size: 26, opacity: 1, dash: false, fill: false },
    canvas: { getActiveObjects: () => [], getActiveObject: () => undefined },
  } as unknown as Drawing;
}

describe("sketch controls", () => {
  it("exposes the active tool and offers only the settings for that tool", () => {
    const pen = drawing("pen");
    const controls = (board: Drawing) => (
      <TooltipProvider>
        <DrawingTools board={board} disabled={false} />
        <Properties board={board} disabled={false} />
      </TooltipProvider>
    );
    const { rerender } = render(controls(pen));
    expect(screen.getByRole("radio", { name: "펜", checked: true })).toBeInTheDocument();
    expect(screen.getByRole("slider", { name: "굵기" })).toBeInTheDocument();
    expect(screen.queryByRole("slider", { name: "글자 크기" })).toBeNull();
    fireEvent.click(screen.getByRole("radio", { name: "텍스트" }));
    expect(pen.use).toHaveBeenCalledWith("text");
    rerender(controls(drawing("text")));
    expect(screen.getByRole("slider", { name: "글자 크기" })).toBeInTheDocument();
    expect(screen.queryByRole("slider", { name: "굵기" })).toBeNull();
    expect(screen.queryByRole("switch", { name: "점선" })).toBeNull();
    rerender(controls(drawing("rectangle")));
    expect(screen.getByRole("switch", { name: "색 채우기" })).toBeInTheDocument();
  });

  it("imports the chosen layer set without leaving the picker", () => {
    const onPick = vi.fn();
    render(
      <Dialog><MapPicker map={{ key: "map", width: 64, height: 32, locations: [], render: vi.fn() }}
        onPick={onPick} cancel={vi.fn()} busy={false} /></Dialog>
    );
    fireEvent.click(screen.getByRole("button", { name: "표시 레이어" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "로케이션" }));
    fireEvent.click(screen.getByRole("button", { name: "전체 맵 가져오기" }));
    expect(onPick).toHaveBeenCalledWith(expect.objectContaining({
      bounds: { left: 0, top: 0, right: 64, bottom: 32 },
      layers: expect.arrayContaining(["locations"]),
    }));
  });
});

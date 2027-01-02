import { act, renderHook, waitFor } from "@testing-library/react";
import { toast } from "sonner";
import { describe, expect, it, vi } from "vitest";

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));

vi.mock("sonner", () => ({ toast: { error: vi.fn() } }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ label: "main" }) }));

import { useGamePlay } from "./gamePlay";

const currentProjectId = () => "a";

describe("useGamePlay", () => {
  it("opens the game or shows why it did not open", async () => {
    const held = { state: "held", tick: 24, savedTick: null, end: null };
    const open = vi
      .fn()
      .mockRejectedValueOnce("빌드한 맵이 없습니다.")
      .mockResolvedValueOnce({ available: true, game: held });
    tauri.invoke.mockImplementation(async (command: string) =>
      command === "game_play_open" ? open() : { available: true, game: null },
    );
    const { result } = renderHook(() => useGamePlay("a", currentProjectId));

    act(() => result.current.open());
    await waitFor(() => expect(result.current.pending).toBeNull());
    expect(toast.error).toHaveBeenCalledWith("빌드한 맵이 없습니다.");

    act(() => result.current.open());
    await waitFor(() => expect(result.current.view?.game).toEqual(held));
  });
});

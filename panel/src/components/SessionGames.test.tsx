import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { SessionGames } from "./SessionGames";
import { invoke } from "@/lib/transport";

vi.mock("@/lib/transport", () => ({ invoke: vi.fn(), isRemote: () => false }));

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

it("keeps the live shot available after closing only the selected game", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  vi.mocked(invoke).mockResolvedValueOnce({
    games: [{id: "g1", seconds: 899, busy: false}],
    shots: [{id:"a", player:2, name:"cast", tick:42, png:"AQI="}],
  }).mockResolvedValue({ games: [], shots: [] });
  render(<SessionGames sessionId="session-1" />);
  expect(await screen.findByText(/14:59/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", {name:"게임 종료"}));
  await waitFor(() => expect(screen.queryByText(/14:59/)).toBeNull());
  expect(invoke).toHaveBeenCalledWith("session_game_view", {sessionId:"session-1", close:"g1"});
  fireEvent.click(screen.getByText("P2 · 틱 42 · cast"));
  expect(await screen.findByRole("dialog")).toBeInTheDocument();
  expect(screen.getByAltText("P2 · 틱 42 · cast")).toHaveAttribute("src", "data:image/png;base64,AQI=");
});

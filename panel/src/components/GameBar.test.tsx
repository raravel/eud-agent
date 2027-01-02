import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { GamePlay } from "@/lib/ipc";

import { GameBar } from "./GameBar";

const RUNNING: GamePlay = { state: "running", tick: 240, savedTick: 120, end: null };

const button = (name: string) => screen.getByRole("button", { name });

const ACTIONS = ["+1틱", "+100틱", "상태 저장", "상태 불러오기"];

describe("GameBar", () => {
  it("sends the action of each button while the game runs", () => {
    const onControl = vi.fn();
    render(<GameBar game={RUNNING} pending={null} onControl={onControl} />);

    expect(screen.getByText("틱 240")).toBeInTheDocument();
    expect(button("상태 불러오기")).toHaveAttribute("title", "틱 120");
    for (const name of ["멈춤", ...ACTIONS, "게임 종료"]) fireEvent.click(button(name));
    expect(onControl.mock.calls).toEqual([
      ["hold"],
      ["advance", 1],
      ["advance", 100],
      ["save"],
      ["load"],
      ["close"],
    ]);
  });

  it("resumes a held game and goes back only to a saved state", () => {
    const onControl = vi.fn();
    render(
      <GameBar
        game={{ ...RUNNING, state: "held", savedTick: null }}
        pending={null}
        onControl={onControl}
      />,
    );

    fireEvent.click(button("계속"));
    expect(onControl).toHaveBeenCalledWith("resume");
    expect(button("상태 불러오기")).toBeDisabled();
  });

  it("leaves only End while a request is pending, the game starts or has ended", () => {
    const { rerender } = render(<GameBar game={RUNNING} pending="save" onControl={vi.fn()} />);
    const expectOnlyEnd = () => {
      for (const name of ["멈춤", ...ACTIONS]) expect(button(name)).toBeDisabled();
      expect(button("게임 종료")).toBeEnabled();
    };
    expectOnlyEnd();

    rerender(
      <GameBar game={{ ...RUNNING, state: "starting" }} pending={null} onControl={vi.fn()} />,
    );
    expectOnlyEnd();

    rerender(
      <GameBar
        game={{ ...RUNNING, state: "ended", end: "창이 닫혔습니다." }}
        pending={null}
        onControl={vi.fn()}
      />,
    );
    expectOnlyEnd();
    expect(screen.getByRole("status")).toHaveTextContent("창이 닫혔습니다.");
  });
});

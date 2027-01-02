import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { invoke } from "@/lib/transport";
import { MapDebugger } from "./MapDebugger";

vi.mock("@/lib/transport", () => ({ invoke: vi.fn() }));

const sample = { frame: 300, units: 12, hash: "ab", memory: {} };
const report = { runtime: { status: "ok" }, debug: {
  timeline: [sample, { ...sample, frame: 600 }], checkpoint: sample, rewound: sample,
  baseline: sample, branches: [{ ...sample, key: 65 }],
} };

describe("MapDebugger", () => {
  it("runs independent keys and branches again from the selected frame", async () => {
    vi.mocked(invoke).mockResolvedValue(report);
    render(<MapDebugger />);
    fireEvent.click(screen.getByText("맵 디버거"));
    fireEvent.click(screen.getByText("실행"));
    expect(await screen.findByText(/상태 일치/)).toBeInTheDocument();
    expect(screen.getByText(/기준과 동일/)).toBeInTheDocument();
    fireEvent.change(screen.getByRole("slider"), { target: { value: "0" } });
    fireEvent.click(screen.getByText("이 지점에서 다시 분기"));
    await waitFor(() => expect(invoke).toHaveBeenLastCalledWith("map_debug_run", expect.objectContaining({
      players: 1, options: expect.objectContaining({ keys: [0, 65, 66], checkpoint: 300 }),
    })));
  });

  it("records the inputs of a test", async () => {
    vi.mocked(invoke).mockResolvedValue({ ...report, debug: { ...report.debug, recorded: true, inputCount: 4 } });
    render(<MapDebugger />);
    fireEvent.click(screen.getByText("맵 디버거"));
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "script" } });
    fireEvent.change(screen.getByPlaceholderText("tests/main.test.js"), { target: { value: "tests/a.test.js" } });
    fireEvent.click(screen.getByText("실행"));
    expect(await screen.findByText(/저장한 입력 수 4/)).toBeInTheDocument();
    expect(invoke).toHaveBeenLastCalledWith("map_debug_run", expect.objectContaining({
      script: "tests/a.test.js", options: { memory: [], record: true, replay: false },
    }));
  });
});

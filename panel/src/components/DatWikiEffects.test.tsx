import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@/lib/transport";
import type { DatWikiSchema } from "@/lib/ipc";
import { DatWikiView } from "./DatWikiView";

vi.mock("@/lib/transport", () => ({ invoke: vi.fn() }));

const effects = [
  { id: 3, name: "Test Spark", width: 32, height: 48, duration: 0.5, iscript: 2, frames: 4, keywords: ["시험 불꽃"] },
  { id: 7, name: "Test Cloud", width: 64, height: 80, duration: 1.5, iscript: 5, frames: 8, keywords: ["시험 구름"] },
];

vi.mock("@/lib/ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/ipc")>()),
  datWikiObject: async (table: string, objectId: number) => ({ table, objectId, values: [] }),
}));

const schema: DatWikiSchema = {
  pictures: false,
  tables: [{ id: "images", kind: "dat", label: "Images", graphic: false, fields: [],
    objects: Array.from({ length: 999 }, (_, id) => ({ id, name: `Image ${id}` })),
  }],
};

describe("DAT wiki effects", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset().mockResolvedValue(effects);
  });

  it("loads reference effects from RAG, searches aliases and shows reference metadata", async () => {
    render(<DatWikiView schema={schema} loading={false} error={null} onRetry={vi.fn()} focus={null} />);
    await waitFor(() => expect(screen.getByRole("button", { name: "이펙트만" })).toBeEnabled());
    expect(invoke).toHaveBeenCalledWith("rag_effects");
    fireEvent.click(screen.getByRole("button", { name: "이펙트만" }));
    expect(screen.getByText("2 / 999")).toBeInTheDocument();
    const effect = effects.find((entry) => entry.keywords.length > 0)!;
    fireEvent.change(screen.getByRole("textbox", { name: "항목 검색" }), { target: { value: effect.keywords[0] } });
    fireEvent.click(screen.getByRole("button", { name: `Image ${effect.id} ${effect.id}` }));
    expect(screen.getByText(effect.name)).toBeInTheDocument();
    expect(screen.getByText(`${effect.width} × ${effect.height} px · ${effect.duration}초 · ${effect.frames}프레임 · iscript ${effect.iscript}`)).toBeInTheDocument();
    expect(screen.getByText(/출처: SCRMaps/)).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByText("값을 읽는 중입니다.")).not.toBeInTheDocument());
  });

  it("combines inclusive size and duration bounds and restores all images when disabled", async () => {
    render(<DatWikiView schema={schema} loading={false} error={null} onRetry={vi.fn()} focus={null} />);
    await waitFor(() => expect(screen.getByRole("button", { name: "이펙트만" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "이펙트만" }));
    const effect = effects[0];
    for (const [label, value] of [["가로 (px)", effect.width], ["세로 (px)", effect.height], ["지속시간 (초)", effect.duration]] as const) {
      for (const bound of ["최소", "최대"]) {
        fireEvent.change(screen.getByRole("spinbutton", { name: `${label} ${bound}` }), { target: { value: String(value) } });
      }
    }
    const expected = effects.filter((entry) => entry.width === effect.width && entry.height === effect.height && entry.duration === effect.duration).length;
    expect(screen.getByText(`${expected} / 999`)).toBeInTheDocument();
    fireEvent.change(screen.getByRole("spinbutton", { name: "가로 (px) 최소" }), { target: { value: String(effect.width + 1) } });
    expect(screen.getByText("일치하는 항목이 없습니다.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "이펙트만" }));
    expect(screen.getByText("999 / 999")).toBeInTheDocument();
  });

  it("clears hidden filters on an external focus request and resets filtered scroll", async () => {
    const props = { schema, loading: false, error: null, onRetry: vi.fn() };
    const view = render(<DatWikiView {...props} focus={null} />);
    await waitFor(() => expect(screen.getByRole("button", { name: "이펙트만" })).toBeEnabled());
    const list = screen.getByRole("list").parentElement!.parentElement!;
    fireEvent.scroll(list, { target: { scrollTop: 20000 } });
    fireEvent.click(screen.getByRole("button", { name: "이펙트만" }));
    expect(screen.getByRole("list").children.length).toBeGreaterThan(0);
    fireEvent.change(screen.getByRole("spinbutton", { name: "가로 (px) 최소" }), { target: { value: "9999" } });
    view.rerender(<DatWikiView {...props} focus={{ table: "images", objectId: 0, nonce: 1 }} />);
    expect(screen.getByText("999 / 999")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "이펙트만" })).toHaveAttribute("aria-pressed", "false");
  });

  it("keeps DAT browsing available while references load", async () => {
    let resolve!: (value: typeof effects) => void;
    vi.mocked(invoke).mockImplementationOnce(() => new Promise((done) => { resolve = done; }));
    render(<DatWikiView schema={schema} loading={false} error={null} onRetry={vi.fn()} focus={null} />);
    expect(screen.getByText("이펙트 참고 정보를 읽는 중입니다.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "이펙트만" })).toBeDisabled();
    expect(screen.getByText("999 / 999")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Image 3 3" }));
    resolve(effects);
    await waitFor(() => expect(screen.getByText("Test Spark")).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Image 3 3" })).toHaveAttribute("aria-current", "true");
  });

  it.each(["empty", "error"])("preserves DAT browsing after %s results and reloads references", async (result) => {
    if (result === "empty") vi.mocked(invoke).mockResolvedValueOnce([]);
    else vi.mocked(invoke).mockRejectedValueOnce(new Error("Index unavailable"));
    render(<DatWikiView schema={schema} loading={false} error={null} onRetry={vi.fn()} focus={null} />);
    const retry = await screen.findByRole("button", { name: "이펙트 다시 불러오기" });
    expect(screen.getByRole("status")).toHaveTextContent(result === "empty" ? "RAG 인덱스에 이펙트 참고 정보가 없습니다." : "이펙트 참고 정보를 읽지 못했습니다.");
    expect(screen.getByText("999 / 999")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "이펙트만" })).toBeDisabled();
    fireEvent.change(screen.getByRole("textbox", { name: "항목 검색" }), { target: { value: "Image 3" } });
    fireEvent.click(screen.getByRole("button", { name: "Image 3 3" }));
    fireEvent.click(retry);
    await waitFor(() => expect(screen.getByText("Test Spark")).toBeInTheDocument());
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("button", { name: "이펙트만" })).toBeEnabled();
    expect(screen.queryByRole("button", { name: "이펙트 다시 불러오기" })).not.toBeInTheDocument();
  });
});

import { useRef, useState } from "react";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { DictationButton } from "./DictationButton";
import { DictationSettings } from "./DictationSettings";
import * as audio from "@/lib/dictation";
import * as transport from "@/lib/transport";

function Composer({ send }: { send: (text: string) => void }) {
  const input = useRef<HTMLTextAreaElement>(null);
  const [text, change] = useState("앞뒤");
  return <form onSubmit={e => { e.preventDefault(); send(text); }}>
    <textarea ref={input} value={text} onChange={e => change(e.target.value)} />
    <DictationButton input={input} change={change} disabled={false} />
    <button type="submit">Send</button>
  </form>;
}

afterEach(() => {
  localStorage.removeItem(audio.storageKey);
  vi.restoreAllMocks();
});

function setup() {
  const send = vi.fn();
  const stop = vi.fn(() => new Uint8Array([1, 2]));
  vi.spyOn(audio, "record").mockResolvedValue(stop);
  const invoke = vi.spyOn(transport, "invoke").mockResolvedValue("CreateUnit");
  render(<><Composer send={send} /><DictationSettings /></>);
  const input = screen.getByRole("textbox") as HTMLTextAreaElement;
  input.setSelectionRange(1, 1);
  vi.spyOn(input.form!.querySelector("div")!, "getClientRects").mockReturnValue([{ width: 1 }] as unknown as DOMRectList);
  return { send, input, invoke, stop };
}

const key = { key: "e", code: "KeyE", ctrlKey: true };

it("toggles with Ctrl+E and inserts at the caret without sending", async () => {
  const { send, input, invoke } = setup();
  fireEvent.keyDown(input, key);
  await screen.findByLabelText("녹음 완료");
  fireEvent.keyUp(input, key);
  expect(invoke).not.toHaveBeenCalled();
  fireEvent.keyDown(input, key);
  await waitFor(() => expect(input.value).toBe("앞 CreateUnit 뒤"));
  expect(send).not.toHaveBeenCalled();
  expect(invoke).toHaveBeenCalledWith("transcribe_dictation", expect.any(Uint8Array), {
    headers: { "x-language": "system" },
  });
});

it("uses the new hold shortcut and queues Enter exactly once with the completed draft", async () => {
  const { send, input, invoke } = setup();
  fireEvent.change(screen.getAllByRole("combobox")[0], { target: { value: "hold" } });
  fireEvent.click(screen.getByText("Ctrl+E"));
  fireEvent.keyDown(screen.getByText(/Ctrl \+ 영문/), { code: "KeyJ", ctrlKey: true });
  expect(audio.preferences().shortcut).toBe("Ctrl+J");
  let resolve!: (text: string) => void;
  invoke.mockReturnValue(new Promise<string>(done => { resolve = done; }));
  fireEvent.keyDown(input, { code: "KeyJ", ctrlKey: true });
  await screen.findByLabelText("녹음 완료");
  fireEvent.keyUp(input, { code: "KeyJ" });
  fireEvent.keyDown(input, { key: "Enter" });
  fireEvent.keyDown(input, { key: "Enter" });
  expect(send).not.toHaveBeenCalled();
  await act(async () => resolve("EUD"));
  expect(send).toHaveBeenCalledExactlyOnceWith("앞 EUD 뒤");
});

it("drops canceled recognition even after a queued send", async () => {
  const { send, input, invoke } = setup();
  let resolve!: (text: string) => void;
  invoke.mockReturnValue(new Promise<string>(done => { resolve = done; }));
  fireEvent.click(screen.getByLabelText("마이크 받아쓰기"));
  fireEvent.click(await screen.findByLabelText("녹음 완료"));
  fireEvent.keyDown(input, { key: "Enter" });
  fireEvent.keyDown(input, { key: "Escape" });
  await act(async () => resolve("EUD"));
  expect(input.value).toBe("앞뒤");
  expect(send).not.toHaveBeenCalled();
});

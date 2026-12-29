import { useRef, useState } from "react";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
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
  const stop = vi.fn(async () => new Uint8Array([1, 2]));
  vi.spyOn(audio, "record").mockResolvedValue(stop);
  const invoke = vi.spyOn(transport, "invoke").mockResolvedValue("CreateUnit");
  render(<><Composer send={send} /><DictationSettings /></>);
  const input = screen.getByRole("textbox") as HTMLTextAreaElement;
  input.setSelectionRange(1, 1);
  vi.spyOn(input.form!.querySelector("div")!, "getClientRects").mockReturnValue([{ width: 1 }] as unknown as DOMRectList);
  return { send, input, invoke, stop };
}

const key = { key: "e", code: "KeyE", ctrlKey: true };

it("previews above the form and only transcribes the remaining audio on stop", async () => {
  const { input, invoke, stop, send } = setup();
  const pcm = new Uint8Array(128000);
  stop.mockResolvedValue(pcm);
  invoke.mockResolvedValueOnce("첫 문장").mockResolvedValueOnce("마지막");
  fireEvent.keyDown(input, key);
  await screen.findByLabelText("녹음 완료");
  const level = vi.mocked(audio.record).mock.calls[0][0];
  act(() => level(0.5, 2.8, pcm.subarray(0, 89600), true));
  await act(async () => level(0, 3.2, pcm.subarray(0, 102400), false));
  const overlay = screen.getByText("첫 문장").parentElement!;
  expect(overlay.parentElement).toBe(input.form);
  expect(overlay).toHaveClass("absolute", "bottom-full");
  expect(input.value).toBe("앞뒤");
  act(() => level(0.4, 4, pcm, true));
  fireEvent.keyDown(input, key);
  await waitFor(() => expect(input.value).toBe("앞 첫 문장 마지막 뒤"));
  expect(invoke.mock.calls.map(call => (call[1] as Uint8Array).length)).toEqual([102400, 25600]);
  expect(invoke.mock.calls[1][2]?.headers).toMatchObject({ "x-context": encodeURIComponent("첫 문장") });
  expect(send).not.toHaveBeenCalled();
});

it("revises an uninterrupted phrase at the pause without duplicating its preview", async () => {
  const recognize = vi.fn().mockResolvedValueOnce("트리").mockResolvedValueOnce("트리거를 만들어");
  const stream = audio.liveTranscript(recognize, vi.fn(), new AbortController().signal);
  const pcm = new Uint8Array(160000);
  stream.update(pcm.subarray(0, 102400), true);
  await new Promise(resolve => setTimeout(resolve, 0));
  stream.update(pcm.subarray(0, 144000), true);
  stream.update(pcm, false);
  expect(await stream.finish(pcm)).toBe("트리거를 만들어");
  expect(recognize.mock.calls.map(([bytes]) => bytes.length)).toEqual([102400, 160000]);
});

it("waits for a pending phrase without retranscribing trailing silence", async () => {
  const controller = new AbortController();
  const recognize = vi.fn(async () => "EUD");
  const stream = audio.liveTranscript(recognize, vi.fn(), controller.signal);
  const pcm = new Uint8Array(128000);
  stream.update(pcm.subarray(0, 48000), true);
  stream.update(pcm.subarray(0, 64000), false);
  stream.update(pcm, false);
  expect(await stream.finish(pcm)).toBe("EUD");
  expect(recognize).toHaveBeenCalledTimes(1);
});

it("discards late partials when recording is canceled", async () => {
  const { input } = setup();
  fireEvent.keyDown(input, key);
  await screen.findByLabelText("녹음 완료");
  await act(async () => {
    vi.mocked(audio.record).mock.calls[0][0](0.4, 4, new Uint8Array(128000), true);
    fireEvent.keyDown(input, { key: "Escape" });
  });
  expect(screen.queryByText("CreateUnit")).toBeNull();
  expect(input.value).toBe("앞뒤");
});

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

it("persists the dictation language selected by keyboard after reopening settings", async () => {
  const user = userEvent.setup();
  const { unmount } = render(<DictationSettings />);
  const language = screen.getByRole("combobox", { name: "인식 언어" });
  expect(language).toHaveAttribute("data-slot", "select-trigger");
  expect(language).toHaveTextContent("시스템 언어 따르기");
  language.focus();
  await user.keyboard("{Enter}");
  await screen.findByRole("option", { name: "English" });
  await user.keyboard("{End}");
  await waitFor(() => expect(screen.getByRole("option", { name: "English" })).toHaveFocus());
  await user.keyboard("{Enter}");
  expect(audio.preferences()).toMatchObject({ language: "en", mode: "toggle" });
  unmount();
  render(<DictationSettings />);
  expect(screen.getByRole("combobox", { name: "인식 언어" })).toHaveTextContent("English");
});

it("uses the new hold shortcut and queues Enter exactly once with the completed draft", async () => {
  const { send, input, invoke } = setup();
  const user = userEvent.setup();
  const mode = screen.getByRole("combobox", { name: "단축키 동작" });
  expect(mode).toHaveAttribute("data-slot", "select-trigger");
  await user.click(mode);
  await user.click(await screen.findByRole("option", { name: "누르고 있는 동안 녹음" }));
  expect(audio.preferences().mode).toBe("hold");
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

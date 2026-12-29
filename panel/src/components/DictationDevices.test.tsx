import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { openMicrophone, preferences, record, storageKey } from "@/lib/dictation";
import { DictationSettings } from "./DictationSettings";

const original = Object.getOwnPropertyDescriptor(navigator, "mediaDevices");
afterEach(() => {
  if (original) Object.defineProperty(navigator, "mediaDevices", original);
  else Reflect.deleteProperty(navigator, "mediaDevices");
  vi.unstubAllGlobals();
  localStorage.removeItem(storageKey);
});

function setup() {
  const track = Object.assign(new EventTarget(), { stop: vi.fn() });
  const stream = { getTracks: () => [track], getAudioTracks: () => [track] };
  const media = Object.assign(new EventTarget(), {
    enumerateDevices: vi.fn().mockResolvedValue([]),
    getUserMedia: vi.fn().mockResolvedValue(stream),
  });
  Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: media });
  return { media, stream, track };
}

it("asks on open, releases the permission stream and restores the selection on reconnect", async () => {
  const { media, track } = setup();
  const user = userEvent.setup();
  const devices = [
    { kind: "audioinput", deviceId: "usb", label: "USB Mic" },
    { kind: "audiooutput", deviceId: "out", label: "Speaker" },
  ];
  media.getUserMedia.mockImplementation(async () => {
    media.enumerateDevices.mockResolvedValue(devices);
    return { getTracks: () => [track] };
  });
  const { unmount } = render(<DictationSettings />);
  const trigger = () => screen.getByRole("combobox", { name: "마이크 입력 장치" });
  expect(trigger()).toHaveTextContent("시스템 기본 마이크");
  expect(media.getUserMedia).not.toHaveBeenCalled();
  await user.click(trigger());
  await user.click(await screen.findByRole("option", { name: "USB Mic" }));
  expect(track.stop).toHaveBeenCalledOnce();
  expect(preferences().deviceId).toBe("usb");
  unmount();
  render(<DictationSettings />);
  await waitFor(() => expect(trigger()).toHaveTextContent("USB Mic"));
  media.enumerateDevices.mockResolvedValue([]);
  act(() => { media.dispatchEvent(new Event("devicechange")); });
  await waitFor(() => expect(trigger()).toHaveTextContent("시스템 기본 마이크"));
  media.enumerateDevices.mockResolvedValue(devices);
  act(() => { media.dispatchEvent(new Event("devicechange")); });
  await waitFor(() => expect(trigger()).toHaveTextContent("USB Mic"));
});

it("retries a missing device with the default but respects denied access", async () => {
  const { media, stream } = setup();
  media.getUserMedia.mockRejectedValueOnce(new DOMException("", "OverconstrainedError"));
  expect(await openMicrophone("usb")).toBe(stream);
  expect(media.getUserMedia.mock.calls[0][0].audio.deviceId).toEqual({ exact: "usb" });
  expect(media.getUserMedia.mock.calls[1][0].audio.deviceId).toBeUndefined();
  media.getUserMedia.mockRejectedValueOnce(new DOMException("", "NotAllowedError"));
  await expect(openMicrophone("usb")).rejects.toMatchObject({ name: "NotAllowedError" });
  expect(media.getUserMedia).toHaveBeenCalledTimes(3);
});

it("switches an active recording to the default input when the chosen track ends", async () => {
  const { media, track } = setup();
  localStorage.setItem(storageKey, JSON.stringify({ deviceId: "usb" }));
  const connect = vi.fn();
  vi.stubGlobal("AudioContext", class {
    audioWorklet = { addModule: vi.fn() };
    resume = vi.fn();
    close = vi.fn();
    createMediaStreamSource = () => ({ connect, disconnect: vi.fn() });
  });
  vi.stubGlobal("AudioWorkletNode", class {
    port = { close: vi.fn() };
    connect = vi.fn();
  });
  const stop = await record(vi.fn(), new AbortController().signal, vi.fn());
  track.dispatchEvent(new Event("ended"));
  await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
  expect(media.getUserMedia.mock.calls[0][0].audio.deviceId).toEqual({ exact: "usb" });
  expect(media.getUserMedia.mock.calls[1][0].audio.deviceId).toBeUndefined();
  await stop();
  expect(track.stop).toHaveBeenCalledOnce();
});

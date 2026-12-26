import { isMacOS } from "@/lib/platform";
import { isRemote } from "@/lib/transport";

export const available = () => !isMacOS() && !isRemote();
export const storageKey = "eud.dictation";
export type Preferences = {
  mode: "toggle" | "hold";
  language: "system" | "en" | "ko";
  shortcut: string;
};
export function preferences(): Preferences {
  let saved: Partial<Preferences> = {};
  try { saved = JSON.parse(localStorage.getItem(storageKey) ?? "{}") ?? {}; } catch { saved = {}; }
  return {
    mode: saved.mode === "hold" ? "hold" : "toggle",
    language: saved.language === "ko" || saved.language === "en" ? saved.language : "system",
    shortcut: /^Ctrl\+(Shift\+)?[A-Z]$/.test(saved.shortcut ?? "") ? saved.shortcut! : "Ctrl+E",
  };
}

export function shortcut(event: KeyboardEvent) {
  if (!event.ctrlKey || event.altKey || event.metaKey || !/^Key[A-Z]$/.test(event.code)) return "";
  return "Ctrl+" + (event.shiftKey ? "Shift+" : "") + event.code.slice(-1);
}

export async function record(onLevel: (level: number, seconds: number) => void, signal: AbortSignal) {
  const stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, noiseSuppression: true } });
  let context: AudioContext | undefined;
  function close() {
    stream.getTracks().forEach(track => track.stop());
    if (context && context.state !== "closed") void context.close();
  }
  try {
    signal.throwIfAborted();
    signal.addEventListener("abort", close, { once: true });
    context = new AudioContext({ sampleRate: 16000 });
    await context.resume();
    await context.audioWorklet.addModule(new URL("./pcm-worklet.js", import.meta.url));
    signal.throwIfAborted();
    const node = new AudioWorkletNode(context, "dictation-pcm");
    const data = new Int16Array(16000 * 120);
    let count = 0;
    let voiced = 0;
    node.port.onmessage = ({ data: samples }: MessageEvent<Float32Array>) => {
      if (signal.aborted) return;
      let energy = 0;
      for (const value of samples) {
        if (count >= data.length) break;
        data[count++] = Math.round(Math.min(1, Math.max(-1, value)) * 32767);
        energy += value * value;
      }
      const rms = Math.sqrt(energy / samples.length);
      if (rms > 0.004) voiced += samples.length;
      onLevel(Math.min(1, rms * 10), count / 16000);
    };
    context.createMediaStreamSource(stream).connect(node).connect(context.destination);
    return () => {
      node.port.close();
      signal.removeEventListener("abort", close);
      close();
      return voiced >= 1600 ? new Uint8Array(data.buffer, 0, count * 2) : null;
    };
  } catch (error) {
    close();
    throw error;
  }
}

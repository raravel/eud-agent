import { isMacOS } from "@/lib/platform";
import { invoke, isRemote } from "@/lib/transport";

export const available = () => !isMacOS() && !isRemote();
export const storageKey = "eud.dictation";
export type Preferences = {
  deviceId: string;
  mode: "toggle" | "hold";
  language: "system" | "en" | "ko";
  shortcut: string;
};
export function preferences(): Preferences {
  let saved: Partial<Preferences> = {};
  try { saved = JSON.parse(localStorage.getItem(storageKey) ?? "{}") ?? {}; } catch { saved = {}; }
  return {
    deviceId: typeof saved.deviceId === "string" && saved.deviceId ? saved.deviceId : "default",
    mode: saved.mode === "hold" ? "hold" : "toggle",
    language: saved.language === "ko" || saved.language === "en" ? saved.language : "system",
    shortcut: /^Ctrl\+(Shift\+)?[A-Z]$/.test(saved.shortcut ?? "") ? saved.shortcut! : "Ctrl+E",
  };
}

export function shortcut(event: KeyboardEvent) {
  if (!event.ctrlKey || event.altKey || event.metaKey || !/^Key[A-Z]$/.test(event.code)) return "";
  return "Ctrl+" + (event.shiftKey ? "Shift+" : "") + event.code.slice(-1);
}

export function liveTranscript(
  recognize: (pcm: Uint8Array, context: string) => Promise<string>,
  preview: (text: string) => void,
  signal: AbortSignal,
) {
  let consumed = 0;
  let lastVoice = 0;
  let lastPause = 0;
  let nextAttempt = 0;
  let pending: Promise<void> | undefined;
  const parts: string[] = [];
  const bytesPerSecond = 32000;
  let draft: { end: number; text: string } | undefined;

  async function append(pcm: Uint8Array, provisional = false) {
    const context = Array.from(parts.join(" ")).slice(-120).join("");
    const text = (await recognize(pcm, context)).trim();
    if (signal.aborted || !text) return;
    if (provisional) {
      draft = { end: consumed + pcm.length, text };
      preview([...parts, text].join(" "));
      return;
    }
    draft = undefined;
    consumed += pcm.length;
    parts.push(text);
    preview(parts.join(" "));
  }

  return {
    update(pcm: Uint8Array, voiced: boolean) {
      if (!voiced && lastVoice <= consumed) {
        consumed = Math.max(consumed, pcm.length - 0.2 * bytesPerSecond);
        return;
      }
      if (voiced) lastVoice = pcm.length;
      else if (pcm.length - lastVoice >= 0.12 * bytesPerSecond) lastPause = pcm.length;
      if (pending || signal.aborted || lastVoice <= consumed) return;
      const duration = (pcm.length - consumed) / bytesPerSecond;
      const silence = (pcm.length - lastVoice) / bytesPerSecond;
      if (draft && lastVoice <= draft.end && silence >= 0.26) {
        parts.push(draft.text);
        consumed = pcm.length;
        draft = undefined;
        nextAttempt = 0;
        return;
      }
      if (pcm.length < nextAttempt && !(draft && silence >= 0.26)) return;
      if (duration < 1.5 || (silence < 0.26 && duration < 3.2)) return;
      const pause = lastPause - consumed >= 1.5 * bytesPerSecond;
      const provisional = !pause && duration < 15;
      const end = pause ? lastPause : pcm.length;
      nextAttempt = end + (provisional ? 2.5 : 1.5) * bytesPerSecond;
      pending = append(pcm.slice(consumed, end), provisional)
        .catch(() => { nextAttempt = pcm.length + 1.5 * bytesPerSecond; })
        .finally(() => { pending = undefined; });
    },
    async finish(pcm: Uint8Array | null) {
      await pending;
      if (signal.aborted || !pcm) return "";
      if (draft && lastVoice <= draft.end) return [...parts, draft.text].join(" ");
      if (!consumed || lastVoice > consumed) {
        await append(pcm.slice(consumed));
      }
      return parts.join(" ");
    },
  };
}

export async function openMicrophone(deviceId: string) {
  const audio = { channelCount: 1, noiseSuppression: true };
  if (deviceId !== "default") {
    try {
      return await navigator.mediaDevices.getUserMedia({ audio: { ...audio, deviceId: { exact: deviceId } } });
    } catch (error) {
      if (!(error instanceof DOMException) || !["OverconstrainedError", "NotFoundError"].includes(error.name)) throw error;
    }
  }
  return navigator.mediaDevices.getUserMedia({ audio });
}

export async function record(
  onLevel: (level: number, seconds: number, pcm: Uint8Array, voiced: boolean) => void,
  signal: AbortSignal,
  onDisconnected: () => void,
) {
  let stream = await openMicrophone(preferences().deviceId);
  let closed = false;
  let context: AudioContext | undefined;
  function close() {
    closed = true;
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
    let speaking = false;
    let fallback = false;
    const streamId = crypto.randomUUID();
    let detection = Promise.resolve();
    node.port.onmessage = ({ data: samples }: MessageEvent<Float32Array>) => {
      if (signal.aborted || count >= data.length) return;
      let energy = 0;
      for (const value of samples) {
        if (count >= data.length) break;
        data[count++] = Math.round(Math.min(1, Math.max(-1, value)) * 32767);
        energy += value * value;
      }
      const rms = Math.sqrt(energy / samples.length);
      const end = count;
      const pcm = new Uint8Array(data.buffer, 0, end * 2);
      detection = detection.then(async () => {
        if (signal.aborted) return;
        if (!fallback) {
          try {
            const score = await invoke<number>("dictation_vad", pcm.slice(-2048), {
              headers: { "x-stream": streamId },
            });
            speaking = score >= (speaking ? 0.35 : 0.5);
          } catch {
            fallback = true;
          }
        }
        if (signal.aborted) return;
        if (fallback) speaking = rms > 0.004;
        if (speaking) voiced += samples.length;
        onLevel(Math.min(1, rms * 10), end / 16000, pcm, speaking);
      });
    };
    const audioContext = context;
    node.connect(audioContext.destination);
    function connect(input: MediaStream) {
      const source = audioContext.createMediaStreamSource(input);
      source.connect(node);
      input.getAudioTracks()[0].addEventListener("ended", async () => {
        if (closed) return;
        source.disconnect();
        try {
          stream = await openMicrophone("default");
          if (closed) stream.getTracks().forEach(track => track.stop());
          else connect(stream);
        } catch {
          if (!closed) onDisconnected();
        }
      }, { once: true });
    }
    connect(stream);
    return async () => {
      node.port.close();
      signal.removeEventListener("abort", close);
      close();
      await detection;
      return voiced >= 1600 ? new Uint8Array(data.buffer, 0, count * 2) : null;
    };
  } catch (error) {
    close();
    throw error;
  }
}

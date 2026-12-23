import { useEffect, useRef, useState } from "react";
import { invoke } from "@/lib/transport";
import type { SessionModelSettings } from "@/providers/types";
import type { LogEntry, PanelState } from "@/state/store";

export function usePromptPrediction(
  sessionId: string | undefined,
  state: PanelState,
  settings: SessionModelSettings | null | undefined,
  enabled: boolean,
  hasDraft: boolean,
) {
  const source = state.predictionSource;
  const cache = useRef(new WeakMap<LogEntry, string>());
  const [result, setResult] = useState<{ source: LogEntry; text: string }>();
  const model = settings?.selectedModel;
  const supportsLow = settings?.models
    .find((entry) => entry.model === model)?.capabilities.reasoningLevels.includes("low") ?? false;

  useEffect(() => {
    if (!source || !sessionId) return;
    if (hasDraft) cache.current.set(source, "");
    if (!enabled || !model || cache.current.has(source)) return;
    const messages = state.log
      .slice(0, state.log.indexOf(source) + 1)
      .filter((entry) => entry.kind === "you" || entry.kind === "agent")
      .slice(-6)
      .map((entry) => [entry.kind === "you" ? "user" : "assistant", entry.text.slice(-2000)]);
    if (!messages.some(([role]) => role === "user")) return;

    const requestId = crypto.randomUUID();
    let pending = true;
    const finish = (text: string | null) => {
      if (!pending || cache.current.has(source)) return;
      pending = false;
      cache.current.set(source, text ?? "");
      setResult({ source, text: text ?? "" });
    };
    void invoke<string | null>("prompt_prediction", {
      id: sessionId, requestId, messages, model, supportsLow,
    }).then(finish, () => finish(null));
    return () => {
      if (!pending) return;
      pending = false;
      void invoke("cancel_prompt_prediction", { requestId }).catch(() => {});
    };
  }, [sessionId, source, state.log, model, supportsLow, enabled, hasDraft]);

  if (!sessionId || !source || !enabled || hasDraft) return undefined;
  return {
    text: cache.current.get(source) ?? (result?.source === source ? result.text : ""),
    dismiss() {
      cache.current.set(source, "");
      setResult({ source, text: "" });
    },
  };
}

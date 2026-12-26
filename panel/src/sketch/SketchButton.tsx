import { lazy, Suspense, useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { PencilRuler } from "lucide-react";
import { PromptInputButton } from "@/components/ai-elements/prompt-input";
import { MAX_ATTACHMENTS_PER_TURN } from "@/lib/attachments";
import type { ChatAttachment } from "@/lib/protocol";
import { sketchStore, type Sketch, type SketchMap } from "./model";

const SketchDialog = lazy(() => import("./SketchDialog"));
type OpenSketch = { id?: string; editor?: boolean };
const event = "eud-open-sketch";

export function openSketch(detail: OpenSketch) {
  window.dispatchEvent(new CustomEvent(event, { detail }));
}

export function EditSketch({ attachment }: { attachment: ChatAttachment }) {
  const { t } = useTranslation();
  if (!/^Sketch-[a-f0-9]{8}\.(png|jpg|jpeg|webp)$/i.test(attachment.name)) return null;
  return <button type="button" className="shrink-0 rounded p-1 text-primary hover:bg-accent"
    title={t("sketch.edit")} aria-label={t("sketch.edit")} onClick={() => openSketch({ id: attachment.id })}>
    <PencilRuler className="size-4" />
  </button>;
}

export interface SketchResult { file: File; sketch: Sketch; note?: string }

export function SketchButton({ map, disabled, stage, discard, attachments, change, prompt, setPrompt }: {
  map?: SketchMap;
  disabled: boolean;
  stage(file: File): Promise<ChatAttachment>;
  discard?(id: string): Promise<void>;
  attachments: ChatAttachment[];
  change: (next: ChatAttachment[]) => void;
  prompt: string;
  setPrompt: (text: string) => void;
}) {
  const { t } = useTranslation();
  const [request, setRequest] = useState<OpenSketch>();
  useEffect(() => {
    const handler = (e: Event) => setRequest((e as CustomEvent<OpenSketch>).detail);
    window.addEventListener(event, handler);
    return () => window.removeEventListener(event, handler);
  }, []);
  const previous = attachments.find((item) => item.id === request?.id);
  const full = !previous && attachments.length >= MAX_ATTACHMENTS_PER_TURN;
  async function save({ file, sketch, note }: SketchResult) {
    if (disabled || full) throw new Error(t("sketch.unavailable"));
    const stored = await stage(file);
    try {
      await sketchStore(stored.id, sketch);
    } catch {
      await discard?.(stored.id);
      throw new Error(t("sketch.storage"));
    }
    const item = { ...stored, sketchNote: note };
    change(previous ? attachments.map((a) => a === previous ? item : a) : [...attachments, item]);
    setRequest(undefined);
    if (previous) void discard?.(previous.id).catch(() => {});
  }
  return <>
    <PromptInputButton type="button" disabled={disabled || full}
      aria-label={t("sketch.title")} onClick={() => setRequest({ editor: !!map })}>
      <PencilRuler className="size-4" />{t("sketch.title")}
    </PromptInputButton>
    {request && createPortal(<Suspense fallback={<div className="fixed inset-0 z-50 grid place-items-center bg-background/75">{t("sketch.loading")}</div>}>
      <SketchDialog sourceId={request.id} map={map} fromEditor={request.editor}
        prompt={prompt} setPrompt={setPrompt} disabled={disabled || full} save={save} close={() => setRequest(undefined)} />
    </Suspense>, document.body)}
  </>;
}

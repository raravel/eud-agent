import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { createPortal, flushSync } from "react-dom";
import { useTranslation } from "react-i18next";
import { Check, LoaderCircle, Mic, X } from "lucide-react";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { Button } from "@/components/ui/button";
import { available, liveTranscript, preferences, record, shortcut, storageKey } from "@/lib/dictation";
import { invoke } from "@/lib/transport";

type Props = {
  input: RefObject<HTMLTextAreaElement | null>;
  change: (text: string) => void;
  disabled: boolean;
};
type Session = {
  controller: AbortController;
  transcript: ReturnType<typeof liveTranscript>;
  stop?: Awaited<ReturnType<typeof record>>;
  queued: boolean;
  key?: string;
};

export function DictationButton({ input, change, disabled }: Props) {
  const { t } = useTranslation();
  const [prefs, setPrefs] = useState(preferences);
  const [phase, setPhase] = useState<"idle" | "starting" | "recording" | "processing">("idle");
  const [queued, setQueued] = useState(false);
  const [meter, setMeter] = useState({ seconds: 0, bars: [] as number[] });
  const [error, setError] = useState("");
  const [preview, setPreview] = useState("");
  const current = useRef<Session | null>(null);
  const anchor = useRef<HTMLDivElement>(null);

  function cancel() {
    current.current?.controller.abort();
    current.current = null;
    setPhase("idle");
    setPreview("");
    setQueued(false);
    setError("");
  }

  async function finish() {
    const session = current.current;
    if (!session) return;
    if (!session.stop) {
      if (phase === "starting") cancel();
      return;
    }
    const pcm = session.stop();
    session.stop = undefined;
    session.key = undefined;
    setPhase("processing");
    try {
      const result = await session.transcript.finish(await pcm);
      if (session !== current.current) return;
      const area = input.current;
      if (!area || !result) {
        cancel();
        setError("empty");
        return;
      }
      const before = area.value.slice(0, area.selectionStart);
      const after = area.value.slice(area.selectionEnd);
      const insertion = (/[^\s([{]$/.test(before) ? " " : "") + result;
      const next = before + insertion + (/^[\p{L}\p{N}]/u.test(after) ? " " : "") + after;
      flushSync(() => {
        change(next);
        cancel();
      });
      area.focus();
      const caret = before.length + insertion.length;
      area.setSelectionRange(caret, caret);
      const submit = area.form?.querySelector<HTMLButtonElement>('button[type="submit"]');
      if (session.queued && submit && !submit.disabled) area.form?.requestSubmit();
    } catch {
      if (session !== current.current) return;
      cancel();
      setError("failed");
    }
  }

  async function start(key?: string) {
    if (disabled || current.current) return;
    const controller = new AbortController();
    const transcript = liveTranscript(
      (pcm, context) => invoke<string>("transcribe_dictation", pcm, {
        headers: { "x-language": prefs.language, ...(context && { "x-context": encodeURIComponent(context) }) },
      }),
      setPreview,
      controller.signal,
    );
    const session: Session = { controller, transcript, queued: false, key };
    current.current = session;
    input.current?.focus();
    setError("");
    setMeter({ seconds: 0, bars: [] });
    setPhase("starting");
    try {
      session.stop = await record((level, seconds, pcm, voiced) => {
        if (current.current !== session) return;
        transcript.update(pcm, voiced);
        setMeter(old => ({ seconds: Math.floor(seconds), bars: [...old.bars.slice(-23), level] }));
        if (seconds >= 120) void finish();
      }, session.controller.signal, () => {
        if (current.current === session) void finish();
      });
      if (current.current === session) setPhase("recording");
    } catch {
      if (current.current !== session) return;
      cancel();
      setError("mic");
    }
  }

  useLayoutEffect(() => () => {
    current.current?.controller.abort();
    current.current = null;
  }, []);

  useEffect(() => {
    const reload = () => setPrefs(preferences());
    window.addEventListener(storageKey, reload);
    window.addEventListener("storage", reload);
    return () => {
      window.removeEventListener(storageKey, reload);
      window.removeEventListener("storage", reload);
    };
  }, []);

  useEffect(() => {
    const form = input.current?.form;
    if (!form || !available()) return;
    function intercept(event: Event) {
      const session = current.current;
      if (!session) return;
      event.preventDefault();
      event.stopPropagation();
      if (phase === "processing") {
        session.queued = true;
        setQueued(true);
      } else if (session.stop) void finish();
    }
    function down(event: KeyboardEvent) {
      if (event.isComposing || event.defaultPrevented) return;
      if (current.current && event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        cancel();
        return;
      }
      if (event.target === input.current && event.key === "Enter" && !event.shiftKey) {
        intercept(event);
        return;
      }
      if (shortcut(event) !== prefs.shortcut || document.querySelector('[role="dialog"]')) return;
      if (!current.current && (disabled || !anchor.current?.getClientRects().length ||
        (event.target instanceof HTMLElement && event.target.closest("input,textarea,[contenteditable=true]") && event.target !== input.current))) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      if (event.repeat) return;
      if (!current.current) void start(prefs.mode === "hold" ? event.code : undefined);
      else if (prefs.mode === "toggle") void finish();
    }
    function up(event: KeyboardEvent) {
      if (current.current?.key && current.current.key === event.code) void finish();
    }
    function blur() {
      if (current.current?.key) cancel();
    }
    form.addEventListener("submit", intercept, true);
    window.addEventListener("keydown", down, true);
    window.addEventListener("keyup", up, true);
    window.addEventListener("blur", blur);
    return () => {
      form.removeEventListener("submit", intercept, true);
      window.removeEventListener("keydown", down, true);
      window.removeEventListener("keyup", up, true);
      window.removeEventListener("blur", blur);
    };
  });

  if (!available()) return null;
  const label = t("settings.dictation.title");
  const form = input.current?.form;
  return (
    <div ref={anchor} className="flex items-center gap-1">
      <TooltipProvider>
        <Tooltip>
          <TooltipTrigger asChild>
            <Button type="button" size="icon-sm" variant="ghost" aria-label={label}
              disabled={disabled || phase === "processing"} aria-pressed={phase !== "idle"}
              onMouseDown={e => e.preventDefault()} onClick={() => void (current.current ? finish() : start())}>
              <Mic className={phase === "idle" ? "size-4" : "size-4 text-destructive"} />
            </Button>
          </TooltipTrigger>
          <TooltipContent>{label} · {t("settings.dictation." + prefs.mode)} <kbd>{prefs.shortcut}</kbd></TooltipContent>
        </Tooltip>
      </TooltipProvider>
      {form && (phase !== "idle" || error) && createPortal(
        <div className="absolute bottom-full left-1/2 z-50 mb-2 w-fit max-w-full -translate-x-1/2 rounded-2xl border bg-popover p-1.5 text-xs text-popover-foreground shadow-lg">
          {error ? <span role="alert" className="block px-2 py-1 text-destructive">{t("settings.dictation." + error)}</span> : (
            <div className="flex items-center justify-center gap-2">
                <Button type="button" size="icon-sm" variant="ghost" aria-label={t("settings.dictation.cancel")} onClick={cancel}><X /></Button>
                {phase === "recording" ? (
                  <>
                    <span className="flex h-6 w-24 items-center justify-center gap-0.5" aria-hidden>
                      {meter.bars.map((value, index) => <i key={index} className="w-0.5 rounded-full bg-destructive" style={{ height: 3 + 20 * value }} />)}
                    </span>
                    <span className="tabular-nums">{Math.floor(meter.seconds / 60)}:{String(meter.seconds % 60).padStart(2, "0")}</span>
                    <Button type="button" size="icon-sm" aria-label={t("settings.dictation.finish")} onClick={() => void finish()}><Check /></Button>
                  </>
                ) : (
                  <span role="status" className="flex items-center gap-1 pr-2"><LoaderCircle className="size-4 animate-spin" />{t("settings.dictation." + (queued ? "queued" : phase))}</span>
                )}
            </div>
          )}
          {preview && <div aria-live="polite" ref={node => { if (node) node.scrollTop = node.scrollHeight; }}
            className="max-h-16 w-80 max-w-full overflow-y-auto break-words px-2 py-1 text-sm leading-5">{preview}</div>}
        </div>,
        form,
      )}
    </div>
  );
}

import { useTranslation } from "react-i18next";
import { useState } from "react";

import { Check, ChevronDown, RefreshCwIcon } from "lucide-react";

import {
  Context,
  ContextContent,
  ContextContentBody,
  ContextContentHeader,
  ContextTrigger,
} from "@/components/ai-elements/context";
import { PromptInputButton } from "@/components/ai-elements/prompt-input";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import type { ContextUsage, SessionModelSettings } from "@/lib/ipc";
import { catalogWarningCopy, PROVIDER_LABELS, REASONING_LABELS } from "@/providers/providerCopy";
import type { ProviderId, ReasoningSelection } from "@/providers/types";

function ProviderMark({ provider }: { provider: ProviderId }) {
  const marks = {
    "claude-code": <g stroke="#df8461" strokeWidth="2.8" strokeLinecap="round">
      {Array.from({ length: 12 }, (_, index) => (
        <path key={index} transform={`rotate(${index * 30} 12 12)`} d={index % 2 ? "M12 12V3" : "M12 12V1.5"} />
      ))}
    </g>,
    codex: <g stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M7 3h10l5 9-5 9H7l-5-9z" />
      <path d="m8 9 3 3-3 3m5 0h3" />
    </g>,
    antigravity: <g strokeWidth="3.5" strokeLinecap="round">
      <path stroke="#5198ff" d="M2 19Q8 18 11 6" />
      <path stroke="#f36354" d="M11 6Q12 3 13 6L16 14" />
      <path stroke="#fbbd35" d="M16 14Q18 19 22 19" />
    </g>,
    ollama: <g stroke="currentColor" strokeWidth="1.8" strokeLinejoin="round">
      <path d="M6 10C2 -2 8 0 9 7h6c1-7 7-9 3 3 6 9-1 12-6 12S0 19 6 10Z" />
      <path strokeLinecap="round" d="M8 14h.1m7.8 0h.1M11 17h2" />
    </g>,
    "opencode-go": <path fill="currentColor" fillRule="evenodd" d="M3 2h18v20H3zM8 7v10h8V7z" />,
    "opencode-zen": <path fill="currentColor" fillRule="evenodd" d="M3 2h18v20H3zM8 7v10h8V7zM9 12h6v4H9z" />,
  };
  return <svg aria-hidden viewBox="0 0 24 24" fill="none" className="size-4 shrink-0">{marks[provider]}</svg>;
}

const CONTEXT_TOKEN_FORMATTER = new Intl.NumberFormat("ko-KR", {
  notation: "compact",
  maximumFractionDigits: 1,
});

function ContextUsageDetails({ usage }: { usage: ContextUsage }) {
  const { t } = useTranslation();
  const rows = [
    [t("providers.prompt.input"), usage.total.inputTokens],
    [t("providers.prompt.cachedInput"), usage.total.cachedInputTokens],
    ...(usage.total.cacheWriteInputTokens > 0
      ? [[t("providers.prompt.cacheWrite"), usage.total.cacheWriteInputTokens] as const]
      : []),
    [t("providers.prompt.output"), usage.total.outputTokens],
    [t("providers.prompt.reasoning"), usage.total.reasoningOutputTokens],
  ] as const;
  return (
    <div className="space-y-2 text-xs">
      <div className="flex items-center justify-between gap-3 font-medium">
        <span>{t("providers.prompt.sessionTotal")}</span>
        <span className="font-mono tabular-nums">
          {CONTEXT_TOKEN_FORMATTER.format(usage.total.totalTokens)}
        </span>
      </div>
      <dl className="space-y-1.5">
        {rows.map(([label, tokens]) => (
          <div key={label} className="flex items-center justify-between gap-3 text-muted-foreground">
            <dt>{label}</dt>
            <dd className="font-mono tabular-nums">
              {CONTEXT_TOKEN_FORMATTER.format(tokens)}
            </dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

export interface ProviderPromptControlsProps {
  settings?: SessionModelSettings | null;
  busy?: boolean;
  disabled?: boolean;
  contextUsage?: ContextUsage | null;
  onChange?(
    model: string,
    reasoning: ReasoningSelection | undefined,
    provider: ProviderId,
  ): void;
  onReload?(): void;
}

export function ProviderPromptControls({
  settings,
  busy = false,
  disabled = false,
  contextUsage,
  onChange,
  onReload,
}: ProviderPromptControlsProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const selected = settings?.models.find(
    (item) => item.provider === settings.provider && item.model === settings.selectedModel,
  );
  const locked = disabled || busy || !onChange;
  const levels = selected?.capabilities.reasoningLevels ?? [];
  const level = levels.find((item) => item === settings?.selectedReasoning?.level)
    ?? (selected?.provider === "ollama" ? undefined : levels[0]);
  const label = selected?.displayName ?? t("providers.prompt.selectModel");
  const levelLabel = level ? REASONING_LABELS[level] : t("providers.prompt.modelDefault");
  const optionClass = "flex min-h-9 w-full cursor-pointer items-center gap-2.5 rounded-lg px-2.5 text-left text-[13px] hover:bg-accent focus-visible:bg-accent focus-visible:outline-none aria-pressed:bg-muted disabled:cursor-default";
  return (
    <>
      {settings && settings.models.length > 0 ? (
        <Popover open={open && !disabled} onOpenChange={setOpen}>
          <PopoverTrigger asChild>
            <button
              type="button"
              aria-label={t("providers.prompt.sessionModel")}
              title={[PROVIDER_LABELS[settings.provider], label, levels.length ? levelLabel : ""].filter(Boolean).join(" · ")}
              disabled={locked}
              className="inline-flex min-h-9 min-w-0 max-w-full cursor-pointer items-center gap-1.5 rounded-lg px-2 text-[13px] text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring disabled:cursor-default disabled:opacity-60 data-[state=open]:bg-accent"
            >
              <ProviderMark provider={settings.provider} />
              <span className="max-w-48 truncate font-medium text-foreground">{label}</span>
              {levels.length > 0 && <span className="shrink-0">· {levelLabel}</span>}
              <ChevronDown className="size-3.5 shrink-0" aria-hidden />
            </button>
          </PopoverTrigger>
          <PopoverContent
            side="top" align="start" sideOffset={8} collisionPadding={8}
            aria-label={t("providers.prompt.selectModel")}
            className="flex max-h-[min(28rem,var(--radix-popover-content-available-height))] w-[min(21rem,calc(100vw-1rem))] flex-col rounded-xl p-1.5 shadow-xl"
          >
            <div className="min-h-0 overflow-y-auto overscroll-contain">
              {settings.models.map((model) => (
                <button
                  type="button"
                  key={model.provider + ":" + model.model}
                  className={optionClass}
                  aria-pressed={model === selected}
                  title={model.description}
                  disabled={locked}
                  onClick={() => {
                    const supported = model.capabilities.reasoningLevels;
                    const next = supported.find((item) => item === level)
                      ?? (model.provider === "ollama" ? undefined : supported[0]);
                    if (model !== selected) onChange?.(model.model, next ? { level: next } : undefined, model.provider);
                    if (!supported.length) setOpen(false);
                  }}
                >
                  <ProviderMark provider={model.provider} />
                  <span className="min-w-0 flex-1 break-words">{model.displayName}</span>
                  <span className="text-[11px] text-muted-foreground">{PROVIDER_LABELS[model.provider]}</span>
                  <span className="size-4 shrink-0">
                    {model === selected && <Check aria-hidden className="size-4 text-primary" />}
                  </span>
                </button>
              ))}
              {settings.provider === "ollama" && (
                <input
                  key={settings.selectedModel}
                  aria-label={t("providers.prompt.sessionModel")}
                  defaultValue={settings.selectedModel}
                  disabled={locked}
                  spellCheck={false}
                  className="mt-1 min-h-9 w-full rounded-lg border border-input bg-background px-2.5 text-xs"
                  onKeyDown={(event) => {
                    if (event.key !== "Enter") return;
                    event.preventDefault();
                    const model = event.currentTarget.value.trim();
                    if (model && model !== settings.selectedModel) onChange?.(model, settings.selectedReasoning, "ollama");
                  }}
                />
              )}
            </div>
            {selected && levels.length > 0 && (
              <div role="group" aria-label={t("providers.prompt.reasoningStep")} className="mt-1.5 shrink-0 border-t border-border px-1 pb-1 pt-2">
                <p className="mb-1.5 px-1 text-xs text-muted-foreground">{t("providers.prompt.reasoningStep")}</p>
                <div className="flex flex-wrap gap-1">
                  {(settings.provider === "ollama" ? [undefined, ...levels] : levels).map((item) => (
                    <button
                      key={item ?? "default"}
                      type="button"
                      disabled={locked}
                      aria-pressed={item === level}
                      className="inline-flex min-h-8 flex-auto cursor-pointer items-center justify-center gap-1 rounded-md px-2 text-xs hover:bg-accent aria-pressed:bg-primary/10 aria-pressed:text-primary"
                      onClick={() => {
                        if (item !== level) onChange?.(selected.model, item ? { level: item } : undefined, selected.provider);
                        setOpen(false);
                      }}
                    >
                      {item === level && <Check className="size-3.5" aria-hidden />}
                      {item ? REASONING_LABELS[item] : t("providers.prompt.modelDefault")}
                    </button>
                  ))}
                </div>
              </div>
            )}
          </PopoverContent>
        </Popover>
      ) : onReload ? (
        <PromptInputButton
          type="button"
          aria-label={t("providers.prompt.reloadLabel")}
          disabled={busy}
          onClick={onReload}
        >
          <RefreshCwIcon
            aria-hidden
            className={`size-4 ${busy ? "animate-spin motion-reduce:animate-none" : ""}`}
          />
          {busy ? t("providers.prompt.reloading") : t("providers.prompt.reload")}
        </PromptInputButton>
      ) : null}
      {settings?.catalogError && (
        <PromptInputButton
          type="button"
          title={catalogWarningCopy(settings.catalogError, settings.models.some((m) => m.provider === settings.provider && m.model !== "provider-default"))}
          disabled={busy || !onReload}
          onClick={onReload}
          className="text-amber-600 dark:text-amber-400"
        >
          <RefreshCwIcon aria-hidden className="size-4" />
          {t("providers.prompt.reload")}
        </PromptInputButton>
      )}
      <ContextMeter usage={contextUsage} />
    </>
  );
}

export function ContextMeter({ usage }: { usage?: ContextUsage | null }) {
  const { t } = useTranslation();
  if (!usage) return null;
  const used = Math.max(0, usage.last.totalTokens);
  if (!usage.modelContextWindow || usage.modelContextWindow < 0) {
    return (
      <span className="px-2 text-xs text-muted-foreground tabular-nums">
        {t("providers.prompt.contextTokens", { tokens: used.toLocaleString() })}
      </span>
    );
  }
  return (
    <Context
      usedTokens={used}
      maxTokens={usage.modelContextWindow}
    >
      <ContextTrigger />
      <ContextContent side="top" align="end">
        <ContextContentHeader />
        <ContextContentBody>
          <ContextUsageDetails usage={usage} />
        </ContextContentBody>
      </ContextContent>
    </Context>
  );
}

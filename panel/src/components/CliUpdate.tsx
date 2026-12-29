import { Channel } from "@tauri-apps/api/core";
import { useEffect, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { invoke } from "@/lib/transport";

type Cli = "codex" | "claude-code";
type Info = {
  managed: boolean;
  current: string | null;
  latest: string | null;
  percent: number | null;
  updated: boolean;
};
type State = Partial<Info> & { pending?: boolean; error?: string; auto: boolean };

const states = new Map<Cli, State>();
const listeners = new Set<() => void>();
const key = (id: Cli) => "cli-auto-update:" + id;
function read(id: Cli) {
  if (!states.has(id)) states.set(id, { auto: localStorage.getItem(key(id)) !== "false" });
  return states.get(id)!;
}
function patch(id: Cli, next: Partial<State>) {
  states.set(id, { ...read(id), ...next });
  listeners.forEach((listener) => listener());
}
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

async function run(id: Cli, apply: boolean, automatic = false) {
  if (read(id).pending) return;
  patch(id, { pending: true, error: undefined, percent: null, updated: false });
  try {
    const progress = new Channel<Info>();
    progress.onmessage = (info) => {
      if (read(id).pending) patch(id, info);
    };
    const info = await invoke<Info>("provider_cli_update", { provider: id, apply, automatic, progress });
    patch(id, { ...info, pending: false });
    if (info.updated) window.dispatchEvent(new CustomEvent("cli-updated", { detail: id }));
  } catch (error) {
    const missingAtStartup = automatic && String(error) === "missing";
    patch(id, { pending: false, error: missingAtStartup ? undefined : String(error), percent: null });
  }
}

let started = false;
export function startCliUpdates() {
  if (started || !("__TAURI_INTERNALS__" in window)) return;
  started = true;
  for (const id of ["codex", "claude-code"] as const) {
    if (read(id).auto) void run(id, true, true);
  }
}

export function CliUpdate({ provider, disabled }: { provider: Cli; disabled: boolean }) {
  const { t } = useTranslation();
  const state = useSyncExternalStore(subscribe, () => read(provider));
  const desktop = "__TAURI_INTERNALS__" in window;
  const { pending, managed, current, latest, percent, error, auto, updated } = state;
  useEffect(() => {
    if (desktop && !pending && !current && !error) {
      void run(provider, false);
    }
  }, [desktop, provider, pending, current, error]);
  if (!desktop) return null;
  const message = pending
    ? percent == null ? t("providers.cli.checking") : t("providers.cli.downloading", { percent })
    : error === "busy" ? t("providers.cli.busy")
    : error ? t("providers.cli.failed")
    : updated ? t("providers.cli.updated")
    : latest === current && latest ? t("providers.cli.current") : null;

  return (
    <div className="mt-3 space-y-2 rounded-md border border-border p-3 text-xs">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span>CLI {current ?? "—"} · {t("providers.cli.latest")} {latest ?? "—"}</span>
        <Button variant="outline" size="sm" disabled={disabled || pending}
          onClick={() => void run(provider, managed === true)}>
          {managed ? t("providers.cli.update") : t("providers.cli.check")}
        </Button>
      </div>
      {managed === true && (
        <label className="flex cursor-pointer items-center gap-2">
          <input type="checkbox" role="switch" checked={auto}
            onChange={(event) => {
              const enabled = event.currentTarget.checked;
              localStorage.setItem(key(provider), String(enabled));
              patch(provider, { auto: enabled });
            }} />
          {t("providers.cli.auto")}
        </label>
      )}
      {managed === false && <p>{t("providers.cli.external")}</p>}
      {percent != null && <progress className="w-full" max={100} value={percent} />}
      {message && <p role="status" className={error ? "text-destructive" : "text-muted-foreground"}>{message}</p>}
    </div>
  );
}

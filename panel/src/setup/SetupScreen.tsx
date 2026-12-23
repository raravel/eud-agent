import { useEffect, useState } from "react";
import { ArrowLeftIcon, BotIcon, CheckIcon, CircleAlertIcon, FolderOpenIcon, Loader2Icon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ProviderCard } from "@/components/ProviderCard";
import { Button } from "@/components/ui/button";
import { euddraftExecutableName } from "@/lib/platform";
import i18n from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { BootstrapView } from "@/setup/bootstrap";
import {
  AVAILABILITY_LABELS,
  PROVIDER_LABELS,
} from "@/providers/providerCopy";
import type {
  ProviderId,
  ProviderModel,
  ProviderStatus,
  ReasoningSelection,
} from "@/providers/types";

function pickErrorText(error: string): string | undefined {
  if (error === "invalid_project_folder") return i18n.t("setup.screen.pickFolder");
  if (error === "invalid_euddraft_path") {
    return i18n.t("setup.screen.pickEuddraft", { name: euddraftExecutableName() });
  }
  return undefined;
}

function projectErrorText(error: string): string {
  const separator = error.indexOf(":");
  if (separator > 0) {
    const detail = error.slice(separator + 1).trim();
    if (detail) return detail;
  }
  if (error.startsWith("project_create_failed:")) {
    return i18n.t("setup.screen.createFailed");
  }
  if (error.startsWith("e3s_import_failed:")) {
    return i18n.t("setup.screen.e3sFailed");
  }
  return pickErrorText(error) ?? i18n.t("setup.screen.pathFailed");
}

export interface SetupScreenProps {
  euddraftPath?: string;
  euddraftValid: boolean;
  pickError: string | null;
  /** Returns to the project launcher; offered while no project is open. */
  onBackToLauncher?: () => void;
  onPickEuddraft(directory?: boolean): void;
  onInstallEuddraft(): void;
  euddraftAction?: "file" | "folder" | "install" | null;
  bootstrapActive?: boolean;
  view: BootstrapView;
  error: string | null;
  onRetry(): void;
  assetsReady: boolean;
  defaultProvider?: ProviderId;
  providers: ProviderStatus[];
  models: Partial<Record<ProviderId, ProviderModel[]>>;
  selectedModels: Partial<Record<ProviderId, string>>;
  selectedReasoning: Partial<Record<ProviderId, ReasoningSelection>>;
  versions?: Partial<Record<ProviderId, string>>;
  channels?: Partial<Record<ProviderId, string>>;
  baseUrls?: Partial<Record<ProviderId, string>>;
  hasApiKeys?: Partial<Record<ProviderId, boolean>>;
  busyProvider?: ProviderId;
  loginPending?: Partial<Record<ProviderId, boolean>>;
  providerErrors: Partial<Record<ProviderId, string>>;
  onSelectProvider(provider: ProviderId): Promise<void> | void;
  onProviderInstall(provider: ProviderId): Promise<void> | void;
  onProviderLogin(provider: ProviderId): Promise<void> | void;
  onProviderLoginCancel(provider: ProviderId): Promise<void> | void;
  onProviderApiKey(provider: ProviderId, key: string): Promise<void> | void;
  onProviderBaseUrl(provider: ProviderId, baseUrl: string): Promise<void> | void;
  onProviderLogout(provider: ProviderId): Promise<void> | void;
  onProviderRefresh(provider: ProviderId): Promise<void> | void;
  onProviderModelChange(
    provider: ProviderId,
    model: string,
    reasoning: ReasoningSelection | undefined,
  ): Promise<void> | void;
}

const STEPS = [
  "setup.screen.stepEuddraft",
  "setup.screen.stepAssets",
  "setup.screen.stepSelect",
  "setup.screen.stepConnect",
] as const;

export function SetupScreen({
  euddraftPath = "",
  euddraftValid,
  pickError,
  onBackToLauncher,
  onPickEuddraft,
  onInstallEuddraft,
  euddraftAction = null,
  bootstrapActive = false,
  view,
  error,
  onRetry,
  assetsReady,
  defaultProvider,
  providers,
  models,
  selectedModels,
  selectedReasoning,
  versions = {},
  channels = {},
  baseUrls = {},
  hasApiKeys = {},
  busyProvider,
  loginPending = {},
  providerErrors,
  onSelectProvider,
  onProviderInstall,
  onProviderLogin,
  onProviderLoginCancel,
  onProviderApiKey,
  onProviderBaseUrl,
  onProviderLogout,
  onProviderRefresh,
  onProviderModelChange,
}: SetupScreenProps) {
  const { t } = useTranslation();
  const [selectedProvider, setSelectedProvider] = useState<ProviderId | "">(
    defaultProvider ?? "",
  );
  useEffect(() => {
    setSelectedProvider(defaultProvider ?? "");
  }, [defaultProvider]);
  const selectedStatus = providers.find(
    (status) => status.provider === selectedProvider,
  );
  const selectedConnected =
    selectedStatus?.availability === "ready" &&
    selectedProvider !== "" &&
    !!selectedModels[selectedProvider];
  const currentStep = !euddraftValid
    ? 0
    : !assetsReady
      ? 1
      : !selectedProvider
        ? 2
        : selectedConnected
          ? 4
          : 3;
  const hasConfiguredEuddraft = euddraftPath.trim().length > 0;

  return (
    <main className="min-h-dvh overflow-y-auto bg-background px-4 py-8 text-foreground sm:px-8">
      <div className="mx-auto w-full max-w-5xl">
        <header className="text-center">
          <p className="text-sm font-medium text-primary">{t("setup.screen.eyebrow")}</p>
          <h1 className="mt-2 text-2xl font-semibold tracking-tight sm:text-3xl">
            {t("setup.screen.title")}
          </h1>
          <p className="mx-auto mt-3 max-w-2xl break-keep text-sm leading-6 text-muted-foreground">
            {t("setup.screen.introBefore")}
            <span className="whitespace-nowrap">{t("setup.screen.introLink")}</span>
            {t("setup.screen.introAfter")}
          </p>
          {onBackToLauncher && (
            <Button variant="ghost" className="mt-4 min-h-11" onClick={onBackToLauncher}>
              <ArrowLeftIcon aria-hidden className="size-4" />
              {t("setup.screen.back")}
            </Button>
          )}
        </header>

        <ol className="mt-8 grid gap-2 rounded-xl border border-border bg-card/60 p-3 sm:grid-cols-4">
          {STEPS.map((stepKey, index) => {
            const label = t(stepKey);
            const state = index < currentStep ? "done" : index === currentStep ? "current" : "pending";
            return (
              <li
                key={label}
                aria-current={state === "current" ? "step" : undefined}
                className={cn(
                  "flex min-h-11 items-center gap-2 rounded-lg px-3 text-sm",
                  state === "current" && "bg-primary/10 text-foreground",
                  state !== "current" && "text-muted-foreground",
                )}
              >
                <span
                  className={cn(
                    "flex size-7 shrink-0 items-center justify-center rounded-full border text-xs font-semibold",
                    state === "done" && "border-emerald-500/40 bg-emerald-500/15 text-emerald-300",
                    state === "current" && "border-primary bg-primary text-primary-foreground",
                    state === "pending" && "border-border bg-muted",
                  )}
                >
                  {state === "done" ? <CheckIcon aria-hidden className="size-4" /> : index + 1}
                </span>
                {label}
              </li>
            );
          })}
        </ol>

        {!euddraftValid && (
          <section className="mx-auto mt-6 max-w-xl rounded-xl border border-border bg-card p-6 shadow-sm">
            <h2 className="text-lg font-semibold">{t("setup.screen.euddraftTitle")}</h2>
            <p className="mt-2 text-sm leading-6 text-muted-foreground">
              {hasConfiguredEuddraft
                ? t("setup.screen.euddraftMissing")
                : t("setup.screen.euddraftAuto")}
            </p>
            {pickError && (
              <p role="alert" className="mt-4 flex gap-2 rounded-md border border-destructive/40 bg-destructive/10 p-3 text-sm text-destructive">
                <CircleAlertIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
                {projectErrorText(pickError)}
              </p>
            )}
            {(bootstrapActive || (!hasConfiguredEuddraft && view.phase === "error")) && (
              <div className="mt-5 rounded-md border border-border bg-muted/40 p-4">
                <div className="flex items-center gap-2 text-sm">
                  <Loader2Icon
                    aria-hidden
                    className={cn(
                      "size-4",
                      bootstrapActive && "animate-spin motion-reduce:animate-none",
                    )}
                  />
                  {view.label}
                </div>
                {view.pct !== null && (
                  <div
                    role="progressbar"
                    aria-label={t("setup.screen.euddraftDownload")}
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={view.pct}
                    className="mt-3 h-2 overflow-hidden rounded-full bg-muted"
                  >
                    <div
                      className="h-full bg-primary transition-transform"
                      style={{ transform: `translateX(${view.pct - 100}%)` }}
                    />
                  </div>
                )}
              </div>
            )}
            {view.phase === "error" && (
              <p role="alert" className="mt-4 text-sm text-destructive">
                {t("setup.screen.euddraftFailed")}
              </p>
            )}
            <div className="mt-5 grid gap-2 sm:grid-cols-2">
              <Button
                className="min-h-11"
                onClick={() => onPickEuddraft(false)}
                disabled={euddraftAction !== null}
              >
                {euddraftAction === "file" ? (
                  <Loader2Icon aria-hidden className="size-4 animate-spin motion-reduce:animate-none" />
                ) : (
                  <FolderOpenIcon aria-hidden className="size-4" />
                )}
                {t("setup.screen.pickFile")}
              </Button>
              <Button
                variant="outline"
                className="min-h-11"
                onClick={() => onPickEuddraft(true)}
                disabled={euddraftAction !== null}
              >
                {euddraftAction === "folder" ? (
                  <Loader2Icon aria-hidden className="size-4 animate-spin motion-reduce:animate-none" />
                ) : (
                  <FolderOpenIcon aria-hidden className="size-4" />
                )}
                {t("setup.screen.pickDir")}
              </Button>
            </div>
            {hasConfiguredEuddraft && (
              <Button
                variant="outline"
                className="mt-2 min-h-11 w-full"
                onClick={onInstallEuddraft}
                disabled={euddraftAction !== null || bootstrapActive}
              >
                {euddraftAction === "install" ? (
                  <Loader2Icon aria-hidden className="size-4 animate-spin motion-reduce:animate-none" />
                ) : (
                  <Loader2Icon aria-hidden className="size-4" />
                )}
                {t("setup.screen.installLatest")}
              </Button>
            )}
            {view.phase === "error" && (
              <Button
                variant="ghost"
                className="mt-2 min-h-11 w-full"
                onClick={hasConfiguredEuddraft ? onInstallEuddraft : onRetry}
                disabled={euddraftAction !== null || bootstrapActive}
              >
                {t("setup.screen.retry")}
              </Button>
            )}
          </section>
        )}

        {euddraftValid && !assetsReady && (
          <section className="mx-auto mt-6 max-w-xl rounded-xl border border-border bg-card p-6 shadow-sm">
            <h2 className="text-lg font-semibold">{t("setup.screen.assetsTitle")}</h2>
            <p className="mt-2 text-sm text-muted-foreground">
              {t("setup.screen.assetsBody")}
            </p>
            <div className="mt-5 rounded-md border border-border bg-muted/40 p-4">
              <div className="flex items-center gap-2 text-sm">
                <Loader2Icon aria-hidden className="size-4 animate-spin motion-reduce:animate-none" />
                {view.label}
              </div>
              {view.pct !== null && (
                <div
                  role="progressbar"
                  aria-label={t("setup.screen.assetsDownload")}
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={view.pct}
                  className="mt-3 h-2 overflow-hidden rounded-full bg-muted"
                >
                  <div
                    className="h-full bg-primary transition-transform"
                    style={{ transform: `translateX(${view.pct - 100}%)` }}
                  />
                </div>
              )}
            </div>
            {(error || view.phase === "error") && (
              <div className="mt-4">
                <p role="alert" className="text-sm text-destructive">
                  {t("setup.screen.assetsFailed")}
                </p>
                <Button variant="outline" className="mt-3 min-h-11" onClick={onRetry}>
                  {t("setup.screen.retry")}
                </Button>
              </div>
            )}
          </section>
        )}

        {euddraftValid && assetsReady && (
          <section className="mx-auto mt-6 max-w-3xl">
            <div className="rounded-2xl border border-border bg-card/70 p-5 shadow-sm sm:p-6">
              <div className="flex items-start gap-3">
                <span className="flex size-11 shrink-0 items-center justify-center rounded-xl bg-primary/10 text-primary">
                  <BotIcon aria-hidden className="size-5" />
                </span>
                <div className="min-w-0">
                  <h2 className="text-lg font-semibold">{t("setup.screen.providerTitle")}</h2>
                  <p className="mt-1 text-sm leading-6 text-muted-foreground">
                    {t("setup.screen.providerBody")}
                  </p>
                </div>
              </div>

              <label className="mt-5 grid gap-2">
                <span className="text-sm font-medium text-foreground">
                  {t("setup.screen.defaultProvider")}
                </span>
                <select
                  aria-label={t("setup.screen.defaultProviderLabel")}
                  className="min-h-16 w-full rounded-xl border border-input bg-background px-4 text-base font-semibold shadow-sm outline-none transition-colors hover:border-primary/50 focus:border-primary focus:ring-2 focus:ring-primary/25 disabled:cursor-not-allowed disabled:opacity-50"
                  value={selectedProvider}
                  disabled={busyProvider !== undefined}
                  onChange={(event) => {
                    const provider = event.target.value as ProviderId;
                    setSelectedProvider(provider);
                    void onSelectProvider(provider);
                  }}
                >
                  <option value="" disabled>
                    {t("setup.screen.selectPlaceholder")}
                  </option>
                  {providers.map((status) => (
                    <option key={status.provider} value={status.provider}>
                      {PROVIDER_LABELS[status.provider]} ·{" "}
                      {AVAILABILITY_LABELS[status.availability]}
                    </option>
                  ))}
                </select>
              </label>

              {!selectedStatus && (
                <p className="mt-4 rounded-xl border border-dashed border-border px-4 py-5 text-center text-sm text-muted-foreground">
                  {t("setup.screen.noSelection")}
                </p>
              )}
            </div>

            {selectedStatus && selectedProvider && (
              <div className="mt-5">
                <div className="mb-3 flex items-center justify-between gap-3">
                  <div>
                    <h2 className="text-base font-semibold">{t("setup.screen.connectTitle")}</h2>
                    <p className="mt-1 text-sm text-muted-foreground">
                      {t("setup.screen.connectBody", { provider: PROVIDER_LABELS[selectedStatus.provider] })}
                    </p>
                  </div>
                  {selectedConnected && (
                    <span className="rounded-full border border-emerald-500/40 bg-emerald-500/10 px-3 py-1.5 text-sm text-emerald-300">
                      {t("setup.screen.ready")}
                    </span>
                  )}
                </div>
                <ProviderCard
                  key={selectedStatus.provider}
                  status={selectedStatus}
                  selected
                  models={models[selectedStatus.provider]}
                  modelsLoaded={models[selectedStatus.provider] !== undefined}
                  selectedModel={selectedModels[selectedStatus.provider]}
                  selectedReasoning={selectedReasoning[selectedStatus.provider]}
                  version={versions[selectedStatus.provider]}
                  channel={channels[selectedStatus.provider]}
                  baseUrl={baseUrls[selectedStatus.provider]}
                  hasApiKey={hasApiKeys[selectedStatus.provider] === true}
                  busy={busyProvider === selectedStatus.provider}
                  loginInProgress={loginPending[selectedStatus.provider] === true}
                  error={providerErrors[selectedStatus.provider]}
                  showDefaultControl={false}
                  onSelectDefault={onSelectProvider}
                  onInstall={onProviderInstall}
                  onLogin={onProviderLogin}
                  onLoginCancel={onProviderLoginCancel}
                  onApiKey={onProviderApiKey}
                  onBaseUrl={onProviderBaseUrl}
                  onLogout={onProviderLogout}
                  onRefresh={onProviderRefresh}
                  onModelChange={onProviderModelChange}
                />
              </div>
            )}
          </section>
        )}
      </div>
    </main>
  );
}

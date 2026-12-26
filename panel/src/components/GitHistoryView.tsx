/**
 * Project history — what replaced request changeset review.
 *
 * A turn no longer stops to ask whether its changes may stay. It applies them,
 * settles, and the app commits the project at the turn boundary. So the panel's
 * review surface becomes a record: the recent commits newest-first, the files
 * each one touched, and their patches. The way back is 되돌리기, which records
 * an inverse commit (`git revert`) rather than erasing anything — the
 * confirmation says so, because "되돌리기" otherwise reads like an undo that
 * removes the entry.
 *
 * The component owns its own loading/selection state and receives the three
 * commands as async props ({@link GitHistoryViewProps.loadLog} /
 * `loadDetail` / `revert`), the same seam E3sImportDialog uses, so it is
 * testable without a Tauri runtime. `revision` is App's cue that the history
 * moved (a new project, or a `git` event) and must be re-read.
 *
 * Added and removed lines carry a +/- gutter as well as their color: the diff
 * has to be readable without relying on color alone. A file the core could not
 * diff (a map, an image, an oversized change) carries `omitted` Korean prose
 * instead of a patch, and that prose is shown verbatim.
 */
import i18n from "@/lib/i18n";
import { useTranslation } from "react-i18next";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  ArrowLeftIcon,
  FileDiffIcon,
  HistoryIcon,
  RefreshCwIcon,
  Undo2Icon,
} from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Spinner } from "@/components/ui/spinner";
import { cn } from "@/lib/utils";
import { truncateForDisplay } from "@/lib/truncate";
import {
  diffGutter,
  formatCommitTime,
  parseCommitPatch,
  parseCommitTrace,
  shortSha,
} from "@/lib/gitHistory";
import type {
  CommitDetail,
  CommitFile,
  CommitRecord,
  CommitSummary,
} from "@/lib/ipc";

export interface GitHistoryViewProps {
  /** Bumped by the App when the history moved (project opened, turn committed). */
  revision: number;
  /** `git_log` — the project's recent commits, newest first. */
  loadLog(): Promise<CommitSummary[]>;
  /** `git_commit_detail` — one commit's files and patches. */
  loadDetail(sha: string): Promise<CommitDetail>;
  /** `git_revert` — record the inverse of one commit. */
  revert(sha: string): Promise<CommitRecord>;
}

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  const text = String(error);
  return text.trim() === "" ? i18n.t("workspace.git.unknownError") : text;
}

/** One file's unified diff, or the Korean reason the core omitted it. */
function FilePatch({ file }: { file: CommitFile }) {
  const { t } = useTranslation();
  if (file.patch === undefined) {
    return (
      <p className="border-t border-border px-2 py-1.5 text-xs text-muted-foreground">
        {file.omitted ?? t("workspace.git.noDiff")}
      </p>
    );
  }
  const { text, truncated } = truncateForDisplay(file.patch);
  const { note, lines } = parseCommitPatch(text);
  return (
    <div className="border-t border-border">
      {note && (
        <p className="bg-muted/30 px-2 py-1 text-[11px] text-muted-foreground">
          {note}
        </p>
      )}
      {lines.length > 0 && (
        <pre className="overflow-x-auto bg-muted/40 p-2 text-xs">
          {lines.map((line, index) => (
            <div
              key={index}
              data-diff={line.kind}
              className={cn(
                "flex gap-2",
                line.kind === "add" && "text-emerald-400",
                line.kind === "del" && "text-destructive",
                line.kind === "hunk" && "text-sky-400",
                line.kind === "file" && "text-muted-foreground",
              )}
            >
              {/* The gutter repeats what the color says, so the diff still
                  reads on a monochrome or color-blind viewing. */}
              <span
                aria-hidden
                className="w-3 shrink-0 select-none text-center font-semibold text-muted-foreground"
              >
                {diffGutter(line.kind)}
              </span>
              <span className="min-w-0 whitespace-pre-wrap break-words">
                {line.kind === "add" || line.kind === "del"
                  ? line.text.slice(1) || " "
                  : line.text || " "}
              </span>
            </div>
          ))}
        </pre>
      )}
      {truncated && (
        <p className="px-2 py-1 text-xs text-amber-400">
          {t("workspace.git.truncated")}
        </p>
      )}
    </div>
  );
}

/** The selected commit: its trace lines, then one card per changed file. */
function CommitDetailPanel({ detail }: { detail: CommitDetail }) {
  const { t } = useTranslation();
  const trace = parseCommitTrace(detail.body);
  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-col gap-1">
        <h3 className="text-sm font-semibold break-words">{detail.subject}</h3>
        <p className="text-[11px] break-words text-muted-foreground">
          <span className="font-mono">{shortSha(detail.sha)}</span>
          {" · "}
          {formatCommitTime(detail.timestamp)}
          {trace.session && (
            <>
              {` · ${t("workspace.git.session")} `}
              <span className="font-mono">{trace.session}</span>
            </>
          )}
          {trace.request && (
            <>
              {` · ${t("workspace.git.request")} `}
              <span className="font-mono">{trace.request}</span>
            </>
          )}
        </p>
      </div>

      {detail.files.length === 0 ? (
        <p className="text-sm text-muted-foreground">
          {t("workspace.git.noFiles")}
        </p>
      ) : (
        detail.files.map((file) => (
          <div
            key={file.path}
            data-testid={`commit-file-${file.path}`}
            className="overflow-hidden rounded border border-border"
          >
            <div className="flex items-center gap-1.5 bg-muted/60 px-2 py-1.5 text-xs">
              <FileDiffIcon
                aria-hidden
                className="size-3.5 shrink-0 text-muted-foreground"
              />
              <span className="min-w-0 break-all font-medium">{file.path}</span>
              <span className="ml-auto shrink-0 font-mono tabular-nums">
                <span className="text-emerald-400">+{file.insertions}</span>
                {" / "}
                <span className="text-destructive">-{file.deletions}</span>
              </span>
            </div>
            <FilePatch file={file} />
          </div>
        ))
      )}
    </div>
  );
}

export function GitHistoryView({
  revision,
  loadLog,
  loadDetail,
  revert,
}: GitHistoryViewProps) {
  const { t } = useTranslation();
  const [commits, setCommits] = useState<CommitSummary[]>([]);
  const [logError, setLogError] = useState<string | null>(null);
  const [logLoading, setLogLoading] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [detail, setDetail] = useState<CommitDetail | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [confirming, setConfirming] = useState<CommitSummary | null>(null);
  const [reverting, setReverting] = useState(false);
  const [revertError, setRevertError] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);
  // Every load races the next one; only the newest result may land.
  const logRunRef = useRef(0);
  const detailRunRef = useRef(0);
  const lastRow = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    const run = ++logRunRef.current;
    let cancelled = false;
    setLogLoading(true);
    void loadLog()
      .then((rows) => {
        if (cancelled || run !== logRunRef.current) return;
        setCommits(rows);
        setLogError(null);
        setSelected((current) =>
          rows.some((row) => row.sha === current) ? current : null,
        );
      })
      .catch((error: unknown) => {
        if (cancelled || run !== logRunRef.current) return;
        setCommits([]);
        setSelected(null);
        setLogError(errorText(error));
      })
      .finally(() => {
        if (cancelled || run !== logRunRef.current) return;
        setLogLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [loadLog, revision, reloadToken]);

  useEffect(() => {
    if (selected === null) {
      setDetail(null);
      setDetailError(null);
      lastRow.current?.focus({ preventScroll: true });
      lastRow.current = null;
      return;
    }
    const run = ++detailRunRef.current;
    let cancelled = false;
    setDetailLoading(true);
    void loadDetail(selected)
      .then((value) => {
        if (cancelled || run !== detailRunRef.current) return;
        setDetail(value);
        setDetailError(null);
      })
      .catch((error: unknown) => {
        if (cancelled || run !== detailRunRef.current) return;
        setDetail(null);
        setDetailError(errorText(error));
      })
      .finally(() => {
        if (cancelled || run !== detailRunRef.current) return;
        setDetailLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [loadDetail, selected, reloadToken]);

  const refresh = useCallback(() => setReloadToken((token) => token + 1), []);

  const confirmRevert = useCallback(async () => {
    if (confirming === null || reverting) return;
    setReverting(true);
    setRevertError(null);
    try {
      await revert(confirming.sha);
      setConfirming(null);
      refresh();
    } catch (error) {
      // The backend refuses a revert on a dirty work tree and says why, in
      // Korean; that sentence is the whole recovery instruction.
      setRevertError(errorText(error));
    } finally {
      setReverting(false);
    }
  }, [confirming, refresh, revert, reverting]);

  return (
    <section
      aria-label={t("workspace.git.title")}
      className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background"
    >
      <header className="flex shrink-0 items-center gap-2 border-b border-border px-3 py-1.5">
        {selected === null ? (
          <>
            <HistoryIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
            <h2 className="text-sm font-semibold">{t("workspace.git.title")}</h2>
            <Badge variant="outline" className="shrink-0 text-[11px]">
              {t("workspace.git.count", { count: commits.length })}
            </Badge>
          </>
        ) : (
          <Button type="button" autoFocus size="sm" variant="ghost" onClick={() => setSelected(null)}>
            <ArrowLeftIcon aria-hidden className="size-4" />
            {t("workspace.git.back")}
          </Button>
        )}
        {logLoading && (
          <Spinner
            aria-label={t("workspace.git.loading")}
            className="size-3.5 shrink-0 motion-reduce:animate-none"
          />
        )}
        <Button
          type="button"
          size="icon"
          variant="ghost"
          className="ml-auto size-8"
          disabled={logLoading || (selected !== null && detailLoading)}
          aria-label={t("workspace.git.refresh")}
          onClick={refresh}
        >
          <RefreshCwIcon className="size-4" />
        </Button>
      </header>

      {/* Keep the list mounted so Back restores its scroll position. */}
      <div hidden={selected !== null} className="min-h-0 flex-1 overflow-y-auto">
        {logError ? (
          <p role="alert" className="px-4 py-3 text-sm text-destructive">
            {logError}
          </p>
        ) : commits.length === 0 ? (
          <p className="px-4 py-3 text-sm text-muted-foreground">
            {logLoading
              ? t("workspace.git.loadingEllipsis")
              : t("workspace.git.empty")}
          </p>
        ) : (
          <ul className="flex flex-col">
            {commits.map((commit) => (
              <li
                key={commit.sha}
                data-testid={`commit-${shortSha(commit.sha)}`}
                className="flex items-center gap-1 border-b border-border/60 px-2 py-1.5 hover:bg-muted/60"
              >
                <button
                  type="button"
                  title={commit.subject}
                  className="min-w-0 flex-1 rounded px-1 py-0.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  onClick={(event) => {
                    lastRow.current = event.currentTarget;
                    setSelected(commit.sha);
                  }}
                >
                  <span className="block truncate text-sm">
                    {commit.subject}
                  </span>
                  <span className="mt-0.5 block text-[11px] text-muted-foreground">
                    <span className="font-mono">{shortSha(commit.sha)}</span>
                    {" · "}
                    {formatCommitTime(commit.timestamp)}
                  </span>
                </button>
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  className="shrink-0"
                  aria-label={t("workspace.git.revertCommit", { subject: commit.subject })}
                  onClick={() => {
                    setRevertError(null);
                    setConfirming(commit);
                  }}
                >
                  <Undo2Icon className="size-3.5" aria-hidden />
                  {t("workspace.git.revert")}
                </Button>
              </li>
            ))}
          </ul>
        )}
      </div>

      {selected !== null && (
        <div className="min-h-0 flex-1 overflow-y-auto px-3 py-3">
          {detailError ? (
            <p role="alert" className="text-sm text-destructive">
              {detailError}
            </p>
          ) : detail === null ? (
            <p className="flex items-center gap-2 text-sm text-muted-foreground">
              <Spinner
                aria-label={t("workspace.git.loadingCommit")}
                className="size-3.5 shrink-0 motion-reduce:animate-none"
              />
              {t("workspace.git.loadingCommitEllipsis")}
            </p>
          ) : (
            <CommitDetailPanel detail={detail} />
          )}
        </div>
      )}

      <Dialog
        open={confirming !== null}
        onOpenChange={(next) => {
          if (reverting) return;
          if (!next) {
            setConfirming(null);
            setRevertError(null);
          }
        }}
      >
        <DialogContent className="sm:max-w-lg">
          <DialogHeader>
            <DialogTitle>{t("workspace.git.confirmTitle")}</DialogTitle>
            <DialogDescription>
              {t("workspace.git.confirmDescription")}
            </DialogDescription>
          </DialogHeader>
          {confirming && (
            <p className="rounded border border-border bg-muted/40 px-3 py-2 text-sm break-words">
              <span className="font-mono text-xs text-muted-foreground">
                {shortSha(confirming.sha)}
              </span>
              {" · "}
              {confirming.subject}
            </p>
          )}
          {revertError && (
            <p role="alert" className="text-sm text-destructive">
              {revertError}
            </p>
          )}
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              disabled={reverting}
              onClick={() => {
                setConfirming(null);
                setRevertError(null);
              }}
            >
              {t("workspace.git.cancel")}
            </Button>
            <Button type="button" disabled={reverting} onClick={confirmRevert}>
              {reverting && (
                <Spinner
                  aria-label={t("workspace.git.reverting")}
                  className="size-3.5 shrink-0 motion-reduce:animate-none"
                />
              )}
              {reverting ? t("workspace.git.revertingEllipsis") : t("workspace.git.revert")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </section>
  );
}

/**
 * Project document viewer — the center-column body of one open file tab.
 *
 * Markdown renders through the shared DiagramResponse (Streamdown) surface,
 * Mermaid fences included, with
 * relative links intercepted back into the file tree; EPS source opens in a
 * read-only Monaco surface highlighted with the TypeScript grammar (EPS is
 * C-like enough for it; the language service is muted in `@/editor/monaco`);
 * an HTML file renders in a sandboxed frame (HtmlPreview) with a switch to its
 * highlighted source, which a search match opens directly;
 * other text uses read-only Monaco. Images and audio load as raw bytes,
 * while other binary or oversized files show the backend's notice.
 * Loading/error/empty states are the parent's (App) responsibility per
 * selected path; the tab path drives rendering even when the file has left
 * the listed tree.
 */
import i18n from "@/lib/i18n";
import { useTranslation } from "react-i18next";
import { RotateCw } from "lucide-react";
import { Suspense, lazy, useEffect, useMemo, useState, type MouseEvent } from "react";

import { DiagramResponse } from "@/components/ai-elements/response";
import { HtmlPreview, isPreviewableHtml } from "@/components/HtmlPreview";
import { mediaType, WorkspaceMedia } from "./WorkspaceMedia";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import {
  WORKSPACE_DOCUMENT_PREFIX,
  type WorkspaceFileEntry,
  type WorkspaceListResponse,
} from "@/lib/ipc";
import type { FileLineTarget } from "@/lib/projectFiles";
import {
  WORKSPACE_LINK_PREFIX,
  resolveWorkspaceLink,
  rewriteWorkspaceMarkdownLinks,
} from "@/components/workspaceLinks";

export interface WorkspaceDocumentProps {
  workspace: WorkspaceListResponse;
  /** The tab's project-relative path. */
  path: string;
  /** The listed file entry for this tab (null for a path that left the tree). */
  file: WorkspaceFileEntry | null;
  /** Whether this tab is on screen; the page of a hidden tab does not run. */
  active: boolean;
  /** The tab's own content, independent of which tab is active. */
  content: string | null;
  loading: boolean;
  error: string | null;
  /** Why a listed file stays closed (binary or oversized); shown in place of content. */
  notice: string | null;
  /** Line to reveal in the editor (search matches); other renderings ignore it. */
  revealLine?: FileLineTarget | null;
  onSelect(file: WorkspaceFileEntry): void;
  /** Opens a link of a rendered HTML page in the system browser. */
  onOpenLink(url: string): void;
}

// Monaco stays in its own async chunk (see MonacoEditor.tsx); it loads the
// first time an EPS tab opens.
const MonacoEditor = lazy(() => import("@/components/MonacoEditor"));

/** Header badge: trusted document state, else what kind of file this is. */
function trustLabel(path: string, file: WorkspaceFileEntry | null): string {
  if (file?.state === "approved" && file.revision) {
    return i18n.t("workspace.document.approvedPlan", { revision: file.revision });
  }
  if (file?.state === "accepted" && file.revision) {
    return i18n.t("workspace.document.accepted", { revision: file.revision });
  }
  if (path.startsWith(WORKSPACE_DOCUMENT_PREFIX)) return i18n.t("workspace.document.review");
  return i18n.t("workspace.document.projectFile");
}

export function WorkspaceDocument({
  workspace,
  path,
  file,
  active,
  content,
  loading,
  error,
  notice,
  revealLine,
  onSelect,
  onOpenLink,
}: WorkspaceDocumentProps) {
  const { t } = useTranslation();
  const lowerPath = path.toLowerCase();
  const markdown = lowerPath.endsWith(".md");
  const eps = lowerPath.endsWith(".eps");
  const html = /\.html?$/.test(lowerPath);
  const previewable = isPreviewableHtml(path);
  const media = mediaType(path);
  const [mode, setMode] = useState<"preview" | "source">(revealLine ? "source" : "preview");
  // A search match asks for a line, which only the source has; opening the
  // file without one shows the page again.
  useEffect(() => {
    setMode(revealLine ? "source" : "preview");
  }, [revealLine]);
  // A re-read of the file remounts the frame, so the page reloads with it.
  const [reloads, setReloads] = useState(0);
  // The page is served by its own protocol, so a file the text viewer keeps
  // closed (oversized, another encoding) still renders.
  const opening = loading && content === null;
  const showPreview = previewable && mode === "preview" && !opening && !error;
  // The editor owns its scroll surface, so its wrapper drops the padded
  // document scroll container the other renderings use.
  const showEditor = !markdown && !media && !showPreview && content !== null && !error && !notice;
  const markdownContent = useMemo(
    () =>
      markdown && content !== null
        ? rewriteWorkspaceMarkdownLinks(content, path, workspace.files)
        : content,
    [markdown, content, path, workspace.files],
  );

  const handleClick = (event: MouseEvent<HTMLDivElement>) => {
    if (!(event.target instanceof Element)) return;
    const anchor = event.target.closest("a[href]");
    const href = anchor?.getAttribute("href");
    if (href?.startsWith(WORKSPACE_LINK_PREFIX)) {
      event.preventDefault();
      // The shell plugin's body click listener opens every `target="_blank"`
      // http(s) link in the system browser whether or not the default was
      // prevented; a link handled here must never reach it.
      event.stopPropagation();
      let linkedPath: string;
      try {
        linkedPath = decodeURIComponent(href.slice(WORKSPACE_LINK_PREFIX.length));
      } catch {
        return;
      }
      const linkedFile = workspace.files.find((candidate) => candidate.path === linkedPath);
      if (linkedFile) onSelect(linkedFile);
      return;
    }
    if (
      !href ||
      href.startsWith("#") ||
      href.startsWith("/") ||
      href.startsWith("//") ||
      href.includes("\\") ||
      /^[a-z][a-z0-9+.-]*:/i.test(href)
    ) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    const linkedFile = resolveWorkspaceLink(workspace.files, path, href);
    if (linkedFile) onSelect(linkedFile);
  };

  return (
    <article aria-label={t("workspace.document.label")} className="flex h-full min-h-0 min-w-0 flex-col overflow-hidden">
      <div className="flex shrink-0 items-center gap-2 border-b border-border bg-muted/30 px-4 py-2 text-xs">
        <span className="min-w-0 flex-1 truncate font-mono">{path}</span>
        {previewable && (
          <>
            {showPreview && (
              <Button
                type="button"
                size="icon-xs"
                variant="ghost"
                aria-label={t("workspace.document.reloadPreview")}
                title={t("workspace.document.reloadPreview")}
                onClick={() => setReloads((count) => count + 1)}
              >
                <RotateCw aria-hidden="true" />
              </Button>
            )}
            <Tabs
              value={mode}
              onValueChange={(value) => setMode(value === "source" ? "source" : "preview")}
            >
              <TabsList
                aria-label={t("workspace.document.viewMode")}
                className="group-data-[orientation=horizontal]/tabs:h-7"
              >
                <TabsTrigger value="preview" className="text-xs">
                  {t("workspace.document.previewMode")}
                </TabsTrigger>
                <TabsTrigger value="source" className="text-xs">
                  {t("workspace.document.sourceMode")}
                </TabsTrigger>
              </TabsList>
            </Tabs>
          </>
        )}
        <Badge variant="outline" className="shrink-0">
          {trustLabel(path, file)}
        </Badge>
      </div>
      <div
        className={
          showEditor || showPreview || media
            ? "min-h-0 flex-1 overflow-hidden"
            : "min-h-0 flex-1 overflow-y-auto p-4"
        }
      >
        {opening ? (
          <div className="flex h-full items-center justify-center gap-2 text-sm text-muted-foreground">
            <Spinner className="size-4" />
            {t("workspace.document.opening")}
          </div>
        ) : showPreview ? (
          active && (
            <HtmlPreview
              key={reloads}
              path={path}
              title={t("workspace.document.preview", { path })}
              onOpenLink={onOpenLink}
            />
          )
        ) : error ? (
          <div
            role="alert"
            className="rounded border border-destructive/40 bg-destructive/10 p-3 text-sm text-destructive"
          >
            {error}
          </div>
        ) : media ? (
          active && (
            <WorkspaceMedia
              key={path}
              workspaceId={workspace.workspaceId}
              path={path}
              type={media}
            />
          )
        ) : notice ? (
          <div
            role="status"
            className="flex h-full items-center justify-center px-6 text-center text-sm text-muted-foreground"
          >
            {notice}
          </div>
        ) : content === null ? (
          <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
            {t("workspace.document.selectHint")}
          </div>
        ) : showEditor ? (
          <Suspense
            fallback={
              <div className="flex h-full items-center justify-center gap-2 text-sm text-muted-foreground">
                <Spinner className="size-4" />
                {t("workspace.document.openingEditor")}
              </div>
            }
          >
            <MonacoEditor
              value={content}
              language={html ? "html" : eps ? "typescript" : undefined}
              fileName={path}
              height="100%"
              readOnly
              ariaLabel={t("workspace.document.source", { path })}
              revealLine={revealLine}
            />
          </Suspense>
        ) : (
          <div
            className="mx-auto max-w-4xl text-sm leading-7"
            onClick={handleClick}
          >
            <DiagramResponse mode="static">{markdownContent ?? content}</DiagramResponse>
          </div>
        )}
      </div>
    </article>
  );
}

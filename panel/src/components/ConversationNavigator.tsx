import { SearchIcon, XIcon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/utils";
import type { LogEntry } from "@/state/store";

interface Bookmark {
  row: number;
  title: string;
  answers: { row: number; text: string }[];
}

function bookmarks(log: LogEntry[], liveAnswer?: string) {
  const items: Bookmark[] = [];
  log.forEach((entry, row) => {
    if (entry.kind === "you") {
      items.push({
        row,
        title: entry.text.trim() || entry.attachments?.map((a) => a.name).join(", ") || "",
        answers: [],
      });
    } else if (entry.kind === "agent") {
      items.at(-1)?.answers.push({ row, text: entry.text });
    }
  });
  if (liveAnswer) items.at(-1)?.answers.push({ row: log.length, text: liveAnswer });
  return items;
}

const visibleTicks = 13;

export function ConversationNavigator({
  log,
  liveAnswer,
  currentRow,
  onJump,
}: {
  log: LogEntry[];
  liveAnswer?: string;
  currentRow: number;
  onJump: (row: number) => void;
}) {
  const { t } = useTranslation();
  const items = useMemo(() => bookmarks(log, liveAnswer), [log, liveAnswer]);
  const [preview, setPreview] = useState<number | null>(null);
  const [searching, setSearching] = useState(false);
  const [query, setQuery] = useState("");
  const root = useRef<HTMLElement>(null);
  const searchButton = useRef<HTMLButtonElement>(null);
  const selected = useRef<HTMLButtonElement>(null);
  const active = items.reduce(
    (current, item, index) => item.row <= currentRow ? index : current,
    0,
  );
  const start = Math.max(0, Math.min(active - 6, items.length - visibleTicks));
  const end = Math.min(items.length, start + visibleTicks);
  const open = searching || preview !== null;

  function close() {
    setSearching(false);
    setPreview(null);
    setQuery("");
  }

  function jump(row: number) {
    close();
    onJump(row);
  }

  useEffect(() => {
    if (!open) return;
    function outside(event: PointerEvent) {
      if (!root.current?.contains(event.target as Node)) close();
    }
    function escape(event: KeyboardEvent) {
      if (event.key !== "Escape") return;
      if (root.current?.contains(document.activeElement)) searchButton.current?.focus();
      close();
    }
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  useEffect(() => {
    if (preview !== null && !searching) {
      selected.current?.scrollIntoView?.({ block: "center" });
    }
  }, [preview, searching]);

  const needle = query.trim().toLowerCase();
  const results = useMemo(() => {
    if (!open) return [];
    return items.flatMap(({ title, answers, row }, index) => {
      const questionMatch = title.toLowerCase().includes(needle);
      const answer = questionMatch
        ? answers[0]
        : answers.find((part) => part.text.toLowerCase().includes(needle));
      if (!questionMatch && !answer) return [];
      const text = answer?.text ?? "";
      const offset = Math.max(0, text.toLowerCase().indexOf(needle) - 32);
      return [{
        index,
        title,
        snippet: (offset ? "…" : "") + text.slice(offset, offset + 260),
        target: questionMatch ? row : answer!.row,
      }];
    });
  }, [items, needle, open]);

  return (
    <nav
      ref={root}
      aria-label={t("chat.navigation.label")}
      className="absolute inset-y-2 right-2 z-10 flex w-7 flex-col items-center justify-center text-muted-foreground"
      onMouseLeave={() => { if (!searching) setPreview(null); }}
      onBlur={(event) => {
        if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) close();
      }}
    >
      <button
        ref={searchButton}
        type="button"
        className="grid size-7 shrink-0 place-items-center rounded-md hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
        aria-label={t("chat.navigation.search")}
        aria-expanded={searching}
        onClick={() => {
          if (searching) close();
          else setSearching(true);
        }}
      >
        <SearchIcon className="size-3.5" />
      </button>
      {start > 0 && <span className="text-[10px] tabular-nums">{start}</span>}
      {items.slice(start, end).map((item, offset) => {
        const index = start + offset;
        return (
          <button
            key={item.row}
            type="button"
            aria-label={t("chat.navigation.jump", { number: index + 1 })}
            aria-current={active === index ? "location" : undefined}
            className="group grid h-3.5 min-h-0 w-7 cursor-pointer place-items-center rounded focus-visible:ring-2 focus-visible:ring-ring"
            onMouseEnter={() => { if (!searching) setPreview(index); }}
            onFocus={() => { if (!searching) setPreview(index); }}
            onClick={() => jump(item.row)}
          >
            <span className={cn(
              "h-0.5 w-2.5 rounded-full bg-muted-foreground/50 transition-all group-hover:w-5 group-hover:bg-foreground",
              active === index && "w-5 bg-foreground",
              preview === index && "w-4 bg-foreground",
            )} />
          </button>
        );
      })}
      {end < items.length && <span className="text-[10px] tabular-nums">{items.length - end}</span>}
      {open && (
        <div className="absolute right-full top-1/2 flex max-h-full w-[min(23rem,75cqw)] -translate-y-1/2 flex-col pr-1.5">
          <div className="flex min-h-0 flex-col rounded-xl border border-border/60 bg-popover p-1.5 text-popover-foreground shadow-xl">
            {searching && (
              <div className="flex items-center gap-2 border-b border-border px-2 py-1.5">
                <SearchIcon className="size-4 shrink-0 text-muted-foreground" />
                <input
                  autoFocus
                  type="search"
                  aria-label={t("chat.navigation.search")}
                  placeholder={t("chat.navigation.placeholder")}
                  className="min-w-0 flex-1 bg-transparent text-sm outline-none"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" && !event.nativeEvent.isComposing && results[0]) jump(results[0].target);
                  }}
                />
                <button type="button" aria-label={t("chat.navigation.close")} onClick={close}>
                  <XIcon className="size-4" />
                </button>
              </div>
            )}
            <div className={cn("min-h-0 overflow-y-auto overscroll-contain", searching ? "max-h-80" : "max-h-52")}>
              {!results.length && <p className="p-4 text-center text-xs text-muted-foreground">{t("chat.navigation.empty")}</p>}
              {results.map(({ index, title, snippet, target }) => {
                const highlighted = !searching && preview === index;
                return (
                  <button
                    key={index}
                    ref={highlighted ? selected : undefined}
                    type="button"
                    className={cn(
                      "block w-full rounded-lg px-2.5 py-1.5 text-left text-xs leading-5 text-muted-foreground hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent",
                      highlighted && "bg-muted text-foreground",
                    )}
                    onClick={() => jump(target)}
                  >
                    <span className={cn("block", highlighted || searching ? "line-clamp-2 font-medium text-foreground" : "truncate")}>
                      {title || t("chat.navigation.attachment")}
                    </span>
                    {(highlighted || searching) && snippet && (
                      <span className="mt-0.5 line-clamp-2 break-words text-muted-foreground">{snippet}</span>
                    )}
                  </button>
                );
              })}
            </div>
          </div>
        </div>
      )}
    </nav>
  );
}

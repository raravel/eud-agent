import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke, isRemote } from "@/lib/transport";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";

type Game = { id: string; seconds: number; busy: boolean };
type Shot = { id: string; player: number; tick: number; name: string; png?: string; unsaved?: boolean };
type View = { games: Game[]; shots: Shot[] };

const scenes: Record<string, string> = {
  __live_start: "app.game.scene.start",
  __live_before_press: "app.game.scene.beforePress",
  __live_after_press: "app.game.scene.afterPress",
  __live_before_click: "app.game.scene.beforeClick",
  __live_after_click: "app.game.scene.afterClick",
  __live_failed: "app.game.scene.failed",
  __live_error: "app.game.scene.error",
};

export function closeSessionGames(sessionId: string) {
  if (!isRemote()) void invoke("session_game_view", { sessionId, close: "*" }).catch(() => {});
}

export function SessionGames({ sessionId }: { sessionId: string }) {
  const { t } = useTranslation();
  const [games, setGames] = useState<Game[]>([]);
  const [shots, setShots] = useState<Shot[]>([]);
  const [selected, select] = useState<Shot | null>(null);
  const [failed, setFailed] = useState(false);
  const strip = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (isRemote() || !("__TAURI_INTERNALS__" in window)) return;
    let done = false;
    let timer: ReturnType<typeof setTimeout>;
    let after: string | undefined;
    async function refresh() {
      let delay = 1000;
      try {
        const view = await invoke<View>("session_game_view", { sessionId, after });
        if (done) return;
        setGames(view.games);
        if (view.shots.length) {
          after = view.shots[view.shots.length - 1].id;
          setShots((prev) => [...prev, ...view.shots].slice(-24));
          if (view.shots.length === 4) delay = 100;
        }
      } catch {
        delay = 5000;
      } finally {
        if (!done) timer = setTimeout(refresh, delay);
      }
    }
    void refresh();
    return () => { done = true; clearTimeout(timer); };
  }, [sessionId]);
  useEffect(() => {
    if (strip.current) strip.current.scrollLeft = strip.current.scrollWidth;
  }, [shots]);
  if (!games.length && !shots.length) return null;
  const caption = (s: Shot) => {
    const scene = Object.hasOwn(scenes, s.name) ? t(scenes[s.name]) : s.name;
    return `P${s.player} · ${t("app.game.tick", { tick: s.tick })} · ${scene}`;
  };
  const close = async (id: string) => {
    try {
      await invoke("session_game_view", { sessionId, close: id });
      setGames(list => list.filter(g => g.id !== id));
      setFailed(false);
    } catch { setFailed(true); }
  };
  return (
    <section className="shrink-0 border-t border-border bg-muted/30 px-3 py-2 text-xs">
      {games.map(g => (
        <div key={g.id} className="flex items-center gap-2 py-1">
          <strong>SC4J · {g.id}</strong>
          <span className="text-muted-foreground tabular-nums">
            {g.busy ? t("app.game.testing") : t("app.game.remaining", {
              time: Math.floor(g.seconds / 60) + ":" + String(g.seconds % 60).padStart(2, "0"),
            })}
          </span>
          <button className="ml-auto rounded border px-2 py-1 hover:bg-muted" onClick={() => void close(g.id)}>
            {t("app.game.close")}
          </button>
        </div>
      ))}
      {failed && <span role="alert">{t("app.game.closeFailed")}</span>}
      <div className="flex gap-2 overflow-x-auto" ref={strip}>
        {shots.map(s => (
          <button key={s.id} className="w-36 shrink-0 text-left" disabled={!s.png}
            title={caption(s)} onClick={() => select(s)}>
            {s.png ? <img className="h-24 w-full rounded bg-black object-contain"
              alt="" src={"data:image/png;base64," + s.png} /> : t("app.game.noShot")}
            <span className="block truncate pt-1">{caption(s)}</span>
            {s.unsaved && t("app.game.unsaved")}
          </button>
        ))}
      </div>
      <Dialog open={!!selected} onOpenChange={open => { if (!open) select(null); }}>
        {selected && <DialogContent aria-describedby={undefined} className="sm:max-w-3xl">
          <DialogTitle>{caption(selected)}</DialogTitle>
          <img className="max-h-[75vh] w-full object-contain" alt={caption(selected)}
            src={"data:image/png;base64," + selected.png} />
        </DialogContent>}
      </Dialog>
    </section>
  );
}

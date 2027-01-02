import { Pause, Play, Square } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { GamePlayPending } from "@/lib/gamePlay";
import type { GamePlay, GamePlayAction } from "@/lib/ipc";

export interface GameBarProps {
  game: GamePlay;
  /** The request in flight. It disables every button but End; "close" disables End too. */
  pending: GamePlayPending | null;
  /** `ticks` is given with "advance" only. */
  onControl(action: GamePlayAction, ticks?: number): void;
}

/** One-line controls of the game in the play window. */
export function GameBar({ game, pending, onControl }: GameBarProps) {
  const { t } = useTranslation();
  const disabled = pending !== null || game.state === "starting" || game.state === "ended";
  const held = game.state === "held";
  const toggleLabel = held ? t("app.game.resume") : t("app.game.hold");
  return (
    <section
      aria-label={t("app.game.label")}
      className="flex items-center gap-2 border-b border-border bg-card px-4 py-2 text-sm"
    >
      <span className="mr-2 shrink-0 tabular-nums">{t("app.game.tick", { tick: game.tick })}</span>
      <Button
        type="button"
        size="icon-sm"
        variant="outline"
        disabled={disabled}
        aria-label={toggleLabel}
        title={toggleLabel}
        onClick={() => onControl(held ? "resume" : "hold")}
      >
        {held ? <Play aria-hidden="true" /> : <Pause aria-hidden="true" />}
      </Button>
      <Button
        type="button"
        size="icon-sm"
        variant="outline"
        disabled={pending === "close"}
        aria-label={t("app.game.close")}
        title={t("app.game.close")}
        onClick={() => onControl("close")}
      >
        <Square aria-hidden="true" />
      </Button>
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={disabled}
        onClick={() => onControl("advance", 1)}
      >
        {t("app.game.advanceOne")}
      </Button>
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={disabled}
        onClick={() => onControl("advance", 100)}
      >
        {t("app.game.advanceHundred")}
      </Button>
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={disabled}
        onClick={() => onControl("save")}
      >
        {t("app.game.save")}
      </Button>
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={disabled || game.savedTick === null}
        title={game.savedTick === null ? undefined : t("app.game.tick", { tick: game.savedTick })}
        onClick={() => onControl("load")}
      >
        {t("app.game.load")}
      </Button>
      <span role="status" className="min-w-0 flex-1 truncate" title={game.end ?? undefined}>
        {game.end}
      </span>
    </section>
  );
}

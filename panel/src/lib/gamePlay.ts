import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";

import {
  GAME_PLAY_EVENT,
  gamePlayControl,
  gamePlayOpen,
  gamePlayState,
  isForeignProjectPayload,
  toGamePlayEventView,
  type GamePlayAction,
  type GamePlayView,
} from "@/lib/ipc";
import { listenToCurrentWindow } from "@/lib/windowEvents";

/** The request in flight: opening the play window or an action on its game. */
export type GamePlayPending = "open" | GamePlayAction;

export interface GamePlayController {
  view: GamePlayView | null;
  pending: GamePlayPending | null;
  open(): void;
  control(action: GamePlayAction, ticks?: number): void;
}

/**
 * Tracks the play window of the open project: loads its view when the project
 * opens and follows the `game-play` events. A new request replaces the one in
 * flight, whose result and error are dropped.
 */
export function useGamePlay(
  projectIdentity: string | null,
  currentProjectId: () => string | undefined,
): GamePlayController {
  const [view, setView] = useState<GamePlayView | null>(null);
  const [pending, setPending] = useState<GamePlayPending | null>(null);
  const requestRef = useRef(0);

  useEffect(() => {
    setView(null);
    setPending(null);
    if (projectIdentity === null) return;
    const loading = ++requestRef.current;
    let active = true;
    let received = false;
    let unlisten: (() => void) | undefined;
    void listenToCurrentWindow<unknown>(GAME_PLAY_EVENT, ({ payload }) => {
      if (!active || isForeignProjectPayload(payload, currentProjectId())) return;
      const next = toGamePlayEventView(payload);
      if (!next) return;
      received = true;
      setView(next);
    }).then((stop) => {
      if (active) unlisten = stop;
      else stop();
    });
    gamePlayState()
      .then((next) => {
        if (active && !received && requestRef.current === loading) setView(next);
      })
      .catch((reason: unknown) => {
        if (active) toast.error(String(reason));
      });
    return () => {
      active = false;
      requestRef.current += 1;
      unlisten?.();
    };
  }, [currentProjectId, projectIdentity]);

  const request = useCallback(
    async (kind: GamePlayPending, call: () => Promise<GamePlayView>) => {
      const id = ++requestRef.current;
      setPending(kind);
      try {
        const next = await call();
        if (requestRef.current === id) setView(next);
      } catch (reason) {
        if (requestRef.current === id) toast.error(String(reason));
      } finally {
        if (requestRef.current === id) setPending(null);
      }
    },
    [],
  );

  const open = useCallback(() => void request("open", () => gamePlayOpen()), [request]);
  const control = useCallback(
    (action: GamePlayAction, ticks?: number) =>
      void request(action, () => gamePlayControl(action, ticks)),
    [request],
  );

  return { view, pending, open, control };
}

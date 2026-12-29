import { Maximize, Minus, Plus } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { workspaceReadBytes } from "@/lib/ipc";

const types = new Map(Object.entries({
  png: "image/png", apng: "image/apng", jpg: "image/jpeg", jpeg: "image/jpeg",
  jfif: "image/jpeg", gif: "image/gif", webp: "image/webp", avif: "image/avif",
  bmp: "image/bmp", ico: "image/x-icon", svg: "image/svg+xml",
  mp3: "audio/mpeg", wav: "audio/wav", ogg: "audio/ogg", oga: "audio/ogg",
  opus: "audio/ogg", flac: "audio/flac", m4a: "audio/mp4", aac: "audio/aac",
  weba: "audio/webm", aif: "audio/aiff", aiff: "audio/aiff", wma: "audio/x-ms-wma",
}));

export function mediaType(path: string) {
  const extension = /\.([^.\/]+)$/.exec(path)?.[1];
  return extension && types.get(extension.toLowerCase());
}

interface MediaProps {
  workspaceId: string;
  path: string;
  type: string;
}

export function WorkspaceMedia({ workspaceId, path, type }: MediaProps) {
  const { t } = useTranslation();
  const [src, setSrc] = useState<string>();
  const [error, setError] = useState<"mediaError" | "mediaReadError">();

  // A local Blob lets the player seek without range requests to the HTML protocol.
  useEffect(() => {
    let disposed = false;
    let url: string | undefined;
    workspaceReadBytes(workspaceId, path).then((bytes) => {
      if (disposed) return;
      url = URL.createObjectURL(new Blob([new Uint8Array(bytes)], { type }));
      setSrc(url);
    }).catch(() => {
      if (!disposed) setError("mediaReadError");
    });
    return () => {
      disposed = true;
      if (url) URL.revokeObjectURL(url);
    };
  }, [workspaceId, path, type]);

  const onError = () => setError("mediaError");
  return (
    <div className="flex size-full flex-col items-center justify-center gap-3 bg-muted/20 p-4">
      {error ? (
        <p role="alert" className="text-sm text-destructive">{t(`workspace.document.${error}`)}</p>
      ) : !src ? (
        <Spinner aria-label={t("workspace.document.opening")} />
      ) : type.startsWith("audio/") ? (
        <>
          <span className="max-w-full truncate text-sm font-medium">{path.split("/").pop()}</span>
          <audio className="w-full max-w-lg" aria-label={path} controls src={src} onError={onError} />
        </>
      ) : (
        <ImageViewer src={src} path={path} onError={onError} />
      )}
    </div>
  );
}

const fit = { scale: 1, x: 0, y: 0 };

function ImageViewer({ src, path, onError }: { src: string; path: string; onError(): void }) {
  const { t } = useTranslation();
  const [view, setView] = useState(fit);
  const drag = useRef<{ id: number; x: number; y: number } | null>(null);
  const zoom = (factor: number) => {
    setView(({ scale, x, y }) => {
      const next = Math.max(0.1, Math.min(16, scale * factor));
      return { scale: next, x: x * next / scale, y: y * next / scale };
    });
  };

  return (
    <>
      <div
        className="min-h-0 w-full flex-1 cursor-grab touch-none overflow-hidden select-none active:cursor-grabbing"
        onWheel={(event) => {
          if (event.deltaY) zoom(event.deltaY < 0 ? 1.25 : 0.8);
        }}
        onPointerDown={(event) => {
          if (event.button !== 0 || !event.isPrimary) return;
          event.currentTarget.setPointerCapture(event.pointerId);
          drag.current = { id: event.pointerId, x: event.clientX - view.x, y: event.clientY - view.y };
        }}
        onPointerMove={(event) => {
          const start = drag.current;
          if (!start || start.id !== event.pointerId) return;
          setView({ ...view, x: event.clientX - start.x, y: event.clientY - start.y });
        }}
        onLostPointerCapture={() => { drag.current = null; }}
      >
        <img
          alt={path}
          src={src}
          draggable={false}
          onError={onError}
          className="size-full object-contain"
          style={{ transform: `translate(${view.x}px, ${view.y}px) scale(${view.scale})` }}
        />
      </div>
      <div className="flex shrink-0 items-center gap-1 rounded-md border border-border bg-background p-1">
        <Button size="icon-sm" variant="ghost" aria-label={t("workspace.document.zoomOut")}
          disabled={view.scale <= 0.1} onClick={() => zoom(0.8)}><Minus /></Button>
        <span className="w-14 text-center text-xs tabular-nums">{Math.round(view.scale * 100)}%</span>
        <Button size="icon-sm" variant="ghost" aria-label={t("workspace.document.zoomIn")}
          disabled={view.scale >= 16} onClick={() => zoom(1.25)}><Plus /></Button>
        <Button size="sm" variant="ghost" onClick={() => setView(fit)}>
          <Maximize />{t("workspace.document.fit")}
        </Button>
      </div>
    </>
  );
}

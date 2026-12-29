import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { available, preferences, shortcut, storageKey, type Preferences } from "@/lib/dictation";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

function MicrophoneSelect({ deviceId, select }: { deviceId: string; select: (id: string) => void }) {
  const { t } = useTranslation();
  const [devices, setDevices] = useState<MediaDeviceInfo[]>([]);
  const [failed, setFailed] = useState(false);
  const version = useRef(0);
  const requesting = useRef(false);
  const media = navigator.mediaDevices;

  async function refresh(requestPermission = false) {
    if (requesting.current) return;
    const id = ++version.current;
    try {
      let inputs = (await media.enumerateDevices()).filter(d => d.kind === "audioinput");
      if (id !== version.current) return;
      if (requestPermission && !inputs.some(d => d.label)) {
        requesting.current = true;
        const stream = await media.getUserMedia({ audio: true });
        try {
          inputs = (await media.enumerateDevices()).filter(d => d.kind === "audioinput");
        } finally {
          stream.getTracks().forEach(track => track.stop());
        }
      }
      if (id !== version.current) return;
      setDevices(inputs.filter(d => d.deviceId && !["default", "communications"].includes(d.deviceId)));
      setFailed(false);
    } catch {
      if (id === version.current) setFailed(true);
    } finally {
      if (id === version.current) requesting.current = false;
    }
  }

  useEffect(() => {
    if (!media) return;
    const reload = () => void refresh();
    reload();
    media.addEventListener("devicechange", reload);
    return () => {
      version.current++;
      media.removeEventListener("devicechange", reload);
    };
  }, [media]);

  const selected = devices.find(d => d.deviceId === deviceId);
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <span>{t("settings.dictation.device")}</span>
        <Select value={selected?.deviceId ?? "default"} onValueChange={select}
          onOpenChange={open => { if (open) void refresh(true); }}>
          <SelectTrigger aria-label={t("settings.dictation.device")} className="w-52 max-w-full" title={selected?.label}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper" align="end" className="max-w-[min(24rem,90vw)]">
            <SelectItem value="default">{t("settings.dictation.defaultDevice")}</SelectItem>
            {devices.map((device, index) => (
              <SelectItem key={device.deviceId} value={device.deviceId}>
                {device.label || t("settings.dictation.unnamedDevice", { number: index + 1 })}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      {failed && <p role="alert" className="text-xs text-destructive">{t("settings.dictation.mic")}</p>}
    </>
  );
}

export function DictationSettings() {
  const { t } = useTranslation();
  const [prefs, update] = useState(preferences);
  const [editing, edit] = useState(false);
  if (!available()) return null;
  function save(change: Partial<Preferences>) {
    const next = { ...prefs, ...change };
    localStorage.setItem(storageKey, JSON.stringify(next));
    window.dispatchEvent(new Event(storageKey));
    update(next);
  }
  return (
    <fieldset className="mt-6 grid gap-3 rounded-xl border p-4 text-sm">
      <legend className="px-1 font-medium">{t("settings.dictation.title")}</legend>
      <MicrophoneSelect deviceId={prefs.deviceId} select={deviceId => save({ deviceId })} />
      {(["mode", "language"] as const).map(key => (
        <div key={key} className="flex flex-wrap items-center justify-between gap-3">
          <span>{t("settings.dictation." + key)}</span>
          <Select value={prefs[key]} onValueChange={value => save({ [key]: value })}>
            <SelectTrigger aria-label={t("settings.dictation." + key)} className="w-52 max-w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent position="popper" align="end">
              {(key === "mode" ? ["toggle", "hold"] : ["system", "ko", "en"]).map(value => (
                <SelectItem key={value} value={value}>
                  {t("settings." + (key === "mode" ? "dictation." : "language.") + value)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      ))}
      <div className="flex items-center justify-between gap-3">
        {t("settings.dictation.shortcut")}
        <Button type="button" variant="outline" onClick={() => edit(true)} onBlur={() => edit(false)}
          onKeyDown={event => {
            if (!editing || event.key === "Tab") return;
            event.preventDefault();
            event.stopPropagation();
            if (event.key === "Escape") edit(false);
            const value = shortcut(event.nativeEvent);
            if (value && !/^Ctrl\+(Shift\+)?[ACPVWXYZ]$/.test(value)) {
              save({ shortcut: value });
              edit(false);
            }
          }}>
          {editing ? t("settings.dictation.press") : prefs.shortcut}
        </Button>
      </div>
    </fieldset>
  );
}

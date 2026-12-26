import { useState } from "react";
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

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { available, preferences, shortcut, storageKey, type Preferences } from "@/lib/dictation";
import { Button } from "@/components/ui/button";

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
        <label key={key} className="flex items-center justify-between gap-3">
          {t("settings.dictation." + key)}
          <select className="rounded-md border bg-background p-2" value={prefs[key]}
            onChange={e => save({ [key]: e.target.value })}>
            {(key === "mode" ? ["toggle", "hold"] : ["system", "ko", "en"]).map(value => (
              <option key={value} value={value}>{t("settings." + (key === "mode" ? "dictation." : "language.") + value)}</option>
            ))}
          </select>
        </label>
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

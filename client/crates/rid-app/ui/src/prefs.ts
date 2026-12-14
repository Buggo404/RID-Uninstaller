import { reactive, watch } from "vue";
import { api } from "./api";

export type SortKey = "name" | "size" | "date" | "publisher" | "version";

const defaults = {
  lang: "auto" as "auto" | "en" | "zh" | "pt" | "es" | "ru",
  theme: "auto" as "auto" | "light" | "dark",
  compact: false,
  /** Per table: the user's column order and the widths they dragged columns to. */
  tables: {} as Record<string, { order: string[]; widths: Record<string, number> }>,
  /** Whether the navigation sidebar is expanded, and whether the details panel is shown. */
  sidebar: true,
  details: true,
  mark32: true,
  confirmUninstall: true,
  quietUninstall: false,
  checkUpdates: true,
  /** A newer version found at start is installed without asking. */
  autoUpdate: false,
  /** Leftovers are deleted for good instead of waiting in quarantine. */
  permanentDelete: false,
  /** How long removed items stay restorable. */
  quarantine: "30" as "7" | "30" | "90" | "never",
  columns: { size: true, date: true, publisher: false, version: false, update: false, traced: true },
  showUpdates: true,
  updates: "collapsed" as "collapsed" | "expanded" | "always",
  highlightRecent: true,
  recentInToolbar: true,
  wizard: "ask" as "ask" | "auto" | "off",
  sort: { key: "name" as SortKey, desc: false },
  /** The model provider of the user's own; a full set takes the AI questions away from the project's server. */
  ai: { baseUrl: "", apiKey: "", model: "" } as { baseUrl: string; apiKey: string; model: string },
};

export type Prefs = typeof defaults;
export const prefs = reactive<Prefs>(structuredClone(defaults));

export function resetColumns() {
  prefs.columns = structuredClone(defaults.columns);
  prefs.sort = structuredClone(defaults.sort);
  prefs.tables = {};
}

export async function loadPrefs() {
  const saved = await api.loadPrefs().catch(() => null);
  if (saved) {
    // Unknown keys from a newer version are dropped; missing ones keep their default.
    for (const key of Object.keys(defaults) as (keyof Prefs)[]) {
      const value = saved[key];
      if (value === undefined || typeof value !== typeof defaults[key]) continue;
      const def = defaults[key];
      (prefs as Record<string, unknown>)[key] = typeof def === "object" ? { ...def, ...(value as object) } : value;
    }
  }
  watch(prefs, (p) => api.savePrefs(p).catch(console.error), { deep: true });
  if (prefs.quarantine !== "never") api.quarantinePurgeOld(Number(prefs.quarantine)).catch(console.error);
}

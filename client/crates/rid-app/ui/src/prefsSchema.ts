/** The preferences' shape and defaults, and reading them from the file of any version. No imports: tested on its own. */

export type SortKey = "name" | "size" | "date" | "publisher" | "version";

export const zoomLevels = ["80", "90", "100", "110", "125", "150"] as const;
export const fontSizes = ["12", "13", "14", "15", "16"] as const;

export const defaults = {
  lang: "auto" as "auto" | "en" | "zh" | "pt" | "es" | "ru" | "fr" | "ja",
  theme: "auto" as "auto" | "light" | "dark" | "catppuccin-frappe",
  fontFamily: "default",
  fontSize: "13" as (typeof fontSizes)[number],
  zoom: "100" as (typeof zoomLevels)[number],
  compact: false,
  /** What the window opens with: a category of the program list, or another page. */
  startPage: "apps" as "all" | "apps" | "system" | "hidden" | "store" | "recent" | "updates" | "startup" | "leftovers",
  /** Per table: the user's column order and the widths they dragged columns to. */
  tables: {} as Record<string, { order: string[]; widths: Record<string, number> }>,
  /** Whether the navigation sidebar is expanded, and whether the details panel is shown. */
  sidebar: true,
  details: true,
  mark32: true,
  confirmUninstall: true,
  quietUninstall: false,
  /** Nothing goes to the RID server: no cleanup rules, no RID updates, no answers from the project's AI. */
  offline: false,
  /** RID itself: look for a newer version at start. */
  checkUpdates: true,
  /** A newer version found at start is installed without asking. */
  autoUpdate: false,
  /** Other software: ask the package managers for newer versions at start, for the badges in the list. */
  checkAppUpdates: false,
  /** Leftovers are deleted for good instead of waiting in quarantine. */
  permanentDelete: false,
  /** How long removed items stay restorable. */
  quarantine: "30" as "7" | "30" | "90" | "never",
  /** Where downloads are kept, in a folder of RID's own inside this one; empty: beside RID's records. */
  downloadFolder: "",
  /** How long downloads are kept. Copies are saved because the user asked, so they stay unless told otherwise. */
  downloadKeep: "never" as "7" | "30" | "90" | "never",
  /** Updates of other software run a few at a time instead of one after another. */
  parallelUpdates: false,
  parallelCount: 3,
  /** How updates of other software reach the internet. A password is not here: Credential Manager has it. */
  proxy: { mode: "auto" as "off" | "auto" | "manual", host: "127.0.0.1", port: 0, username: "" },
  columns: { size: true, date: true, publisher: false, version: false, update: false, traced: true },
  showUpdates: true,
  updates: "collapsed" as "collapsed" | "expanded" | "always",
  highlightRecent: true,
  recentInToolbar: true,
  /** Clicking the search box, or typing into the window, searches every page instead of the current one. */
  globalSearch: false,
  wizard: "ask" as "ask" | "auto" | "off",
  /** What happens to the leftovers found: only certain ones selected, all selected, or removed without showing the list. */
  review: "certain" as "certain" | "all" | "auto",
  sort: { key: "name" as SortKey, desc: false },
  /**
   * The model provider of the user's own; switched on and complete, it takes the AI questions away from
   * the project's server. The key is not here: it is kept in Windows Credential Manager.
   */
  ai: {
    enabled: false,
    baseUrl: "",
    model: "",
    /* 0, -1 and "" leave it to the provider: nothing is sent. */
    /** Question and answer together; what is known about the program is shortened to fit. */
    contextTokens: 0,
    maxTokens: 0,
    temperature: -1,
    reasoning: "" as "" | "none" | "low" | "medium" | "high",
    /** Ask the provider to hold the model to JSON. */
    jsonMode: false,
    timeoutSeconds: 100,
    systemProxy: true,
  },
};

/** What the numbers may be when they are set. */
export const aiLimits = {
  contextTokens: [2048, 10_000_000],
  maxTokens: [64, 1_000_000],
  temperature: [0, 2],
  timeoutSeconds: [10, 900],
} as const;

export type Prefs = typeof defaults;

/** Values a setting may take; anything else in the file falls back to the default. */
const choices: Partial<Record<keyof Prefs, readonly string[]>> = {
  lang: ["auto", "en", "zh", "pt", "es", "ru", "fr", "ja"],
  theme: ["auto", "light", "dark", "catppuccin-frappe"],
  fontSize: fontSizes,
  zoom: zoomLevels,
  startPage: ["all", "apps", "system", "hidden", "store", "recent", "updates", "startup", "leftovers"],
  quarantine: ["7", "30", "90", "never"],
  downloadKeep: ["7", "30", "90", "never"],
  updates: ["collapsed", "expanded", "always"],
  wizard: ["ask", "auto", "off"],
  review: ["certain", "all", "auto"],
};

/** Keeps the fields of `saved` that have the default's type, one level down, and the default for the rest. */
function merge<T extends object>(def: T, saved: unknown): T {
  if (!saved || typeof saved !== "object" || Array.isArray(saved)) return structuredClone(def);
  const out = structuredClone(def) as Record<string, unknown>;
  const src = saved as Record<string, unknown>;
  const free = Object.keys(def).length === 0; // A map such as `tables`: every key is the user's.
  for (const key of free ? Object.keys(src) : Object.keys(def)) {
    const value = src[key];
    const want = (def as Record<string, unknown>)[key];
    if (value === undefined) continue;
    if (free) out[key] = value;
    else if (typeof value === typeof want && Array.isArray(value) === Array.isArray(want)) out[key] = value;
  }
  return out as T;
}

/** The preferences from the file of any earlier version: unknown keys are dropped, wrong ones get their default. */
export function migrate(saved: Record<string, unknown> | null): Prefs {
  const out = structuredClone(defaults);
  if (!saved) return out;
  for (const key of Object.keys(defaults) as (keyof Prefs)[]) {
    const value = saved[key];
    const def = defaults[key];
    if (value === undefined || typeof value !== typeof def) continue;
    if (typeof def === "object") (out as Record<string, unknown>)[key] = merge(def, value);
    else if (choices[key] && !choices[key]!.includes(value as string)) continue;
    else (out as Record<string, unknown>)[key] = value;
  }
  // 0.2 and earlier had no switch: a provider was in use as soon as anything was filled in.
  const ai = saved.ai as Record<string, unknown> | undefined;
  if (ai && typeof ai === "object" && typeof ai.enabled !== "boolean") {
    out.ai.enabled = Boolean(String(ai.baseUrl ?? "").trim() || String(ai.model ?? "").trim());
  }
  out.fontFamily = out.fontFamily.trim();
  if (!out.fontFamily || /[\u0000-\u001f\u007f-\u009f]/u.test(out.fontFamily)) out.fontFamily = defaults.fontFamily;
  if (!(Number.isInteger(out.parallelCount) && out.parallelCount >= 2 && out.parallelCount <= 6)) out.parallelCount = defaults.parallelCount;
  if (!["off", "auto", "manual"].includes(out.proxy.mode)) out.proxy.mode = defaults.proxy.mode;
  if (!(Number.isInteger(out.proxy.port) && out.proxy.port >= 0 && out.proxy.port <= 65535)) out.proxy.port = 0;
  for (const key of Object.keys(aiLimits) as (keyof typeof aiLimits)[]) {
    const [least, most] = aiLimits[key];
    const whole = key === "temperature" || Number.isInteger(out.ai[key]);
    if (!whole || !(out.ai[key] >= least && out.ai[key] <= most)) out.ai[key] = defaults.ai[key];
  }
  if (!["", "none", "low", "medium", "high"].includes(out.ai.reasoning)) out.ai.reasoning = "";
  return out;
}

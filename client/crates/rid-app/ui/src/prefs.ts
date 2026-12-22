import { reactive, ref, watch } from "vue";
import { api } from "./api";
import { type Prefs, defaults, migrate } from "./prefsSchema";

export type { Prefs, SortKey } from "./prefsSchema";
export const prefs = reactive<Prefs>(structuredClone(defaults));

export function resetColumns() {
  prefs.columns = structuredClone(defaults.columns);
  prefs.sort = structuredClone(defaults.sort);
  prefs.tables = {};
}

/** The last save that failed, shown in Preferences with a way to try again. Empty while all is saved. */
export const saveError = ref("");

let saving: Promise<void> = Promise.resolve();
let pending = false;

/** One save at a time and always of the latest state: a slow disk never writes an older state last. */
export function savePrefs(): Promise<void> {
  if (pending) return saving;
  pending = true;
  saving = saving.then(async () => {
    pending = false;
    try {
      await api.savePrefs(JSON.parse(JSON.stringify(prefs)));
      saveError.value = "";
    } catch (e) {
      saveError.value = String(e);
    }
  });
  return saving;
}

export async function loadPrefs() {
  const saved = await api.loadPrefs().catch(() => null);
  Object.assign(prefs, migrate(saved));
  watch(prefs, () => void savePrefs(), { deep: true });
  // Also tells the administrator side how long machine batches are kept, so it can drop old ones whenever it runs.
  const keep = () => api.quarantinePurgeOld(prefs.quarantine === "never" ? null : Number(prefs.quarantine)).catch(console.error);
  keep();
  watch(() => prefs.quarantine, keep);
  // Only at start: a period tried out in Preferences does not delete anything yet. "Never" still clears
  // what an interrupted download left, hence a period nothing reaches.
  api.downloadsClean(prefs.downloadKeep === "never" ? 36500 : Number(prefs.downloadKeep)).catch(console.error);
}

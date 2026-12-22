import { listen } from "@tauri-apps/api/event";
import { reactive } from "vue";
import { type Release, api, localMessage } from "./api";
import { t } from "./i18n";
import { type Meter, setProgress } from "./upgradeTasks";

/** RID's own update: what is offered, how far it is, and what the last one came to. */
export const own = reactive({
  release: null as Release | null,
  phase: "offered" as "offered" | "downloading" | "ready" | "installing",
  error: "",
  /** The version this one was just updated to. */
  updated: "",
  open: false,
  meter: { progress: null, speed: null, samples: [] } as Meter,
});

export async function checkOwnUpdate() {
  // What is being downloaded or installed stays what it is.
  if (own.phase === "downloading" || own.phase === "installing") return own.release;
  const before = own.release?.version;
  own.release = await api.checkUpdate();
  if (own.release?.version !== before) Object.assign(own, { phase: "offered", error: "" });
  return own.release;
}

/** Downloads, or goes on with, the release on offer. Returns whether it is ready to be installed. */
export async function downloadOwnUpdate(): Promise<boolean> {
  if (own.phase === "ready") return true;
  if (own.phase !== "offered" || !own.release || own.release.manual) return false;
  Object.assign(own, { phase: "downloading", error: "" });
  setProgress(own.meter, null, 0);
  const unlisten = await listen<[number, number | null]>("update-progress", ({ payload: [done, total] }) =>
    setProgress(own.meter, total ? { done, total } : null, Date.now()),
  );
  try {
    await api.updateDownload();
    own.phase = "ready";
    return true;
  } catch (e) {
    own.phase = "offered";
    // Stopped by the user: nothing went wrong.
    if (String(e) !== "the download was stopped") own.error = localMessage(String(e));
    return false;
  } finally {
    unlisten();
  }
}

/** Closes RID when it works. */
export async function installOwnUpdate() {
  if (own.phase !== "ready") return;
  Object.assign(own, { phase: "installing", error: "" });
  try {
    await api.updateInstall(t("upd.stuck"));
  } catch (e) {
    Object.assign(own, { phase: "ready", error: localMessage(String(e)) });
  }
}

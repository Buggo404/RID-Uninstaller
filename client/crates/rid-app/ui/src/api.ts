import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { type MsgKey, t } from "./i18n";
import type { Prefs } from "./prefsSchema";

export type Category = "apps" | "system" | "hidden" | "store" | "packages";

/** Where a list entry comes from; shown as-is, these are product names. */
export const SOURCES = {
  registry: "",
  store: "Microsoft Store",
  steam: "Steam",
  scoop: "Scoop",
  chocolatey: "Chocolatey",
  winget: "WinGet",
  npm: "npm",
  pip: "pip",
  cargo: "Cargo",
  dotnet: ".NET Tool",
  vcpkg: "vcpkg",
};

export interface App {
  id: string;
  source: keyof typeof SOURCES;
  name: string;
  version: string;
  publisher: string;
  category: Category;
  parent: string | null;
  install_date: string | null;
  size_kb: number | null;
  install_location: string;
  uninstall_string: string;
  quiet_uninstall_string: string;
  modify_path: string;
  icon: string;
  url: string;
  reg_path: string;
  is_msi: boolean;
  is_32bit: boolean;
  traced: boolean;
  /** A newer version a package manager offers, when this program is one of its packages. */
  update: string | null;
  broken: boolean;
}

export interface Inventory {
  apps: App[];
  warnings: string[];
}

/** Which installer built a program or setup file (see `installer.rs`), with its silent switches. */
export interface InstallerInfo {
  kind: string;
  silent_uninstall: string | null;
  silent_install: string[];
}

/** One package with a newer version, as its package manager reported it. */
export interface UpdateItem {
  id: string;
  source: keyof typeof SOURCES;
  name: string;
  installed: string;
  available: string;
}

/** The sources that can fetch a newer version without installing it (see `downloads.rs`). */
export const canSave = (u: UpdateItem) => u.source === "winget" || u.source === "pip";

export interface Cleaned {
  files: number;
  size_kb: number;
  kept: [path: string, why: "in_use" | "changed" | "failed"][];
}

export type SourceName = keyof typeof SOURCES;

/** How one source took the question for updates. */
export interface SourceReport {
  source: SourceName;
  /** `missing`: not on this computer, or not for this account. */
  state: "answered" | "missing" | "failed";
  updates: number;
  reason: string;
}

export interface UpdatesReport {
  updates: UpdateItem[];
  sources: SourceReport[];
  /** (program id, the update that belongs to it): which rows carry a badge. */
  badges: [string, UpdateItem][];
  /** (update id, the program whose icon stands for it) */
  looks: [string, string][];
  /** A proxy was entered by hand, but WinGet went without it. */
  winget_direct: boolean;
}

/** A newer version of RID itself. */
export interface Release {
  version: string;
  notes: string;
  portable: boolean;
  /** Nothing this edition could replace itself with: the user downloads it. */
  manual: boolean;
  /** Tried before without success, so it is not installed unasked. */
  failed: boolean;
}

/** What changes the system now; the backend allows one at a time. */
export type Activity = "uninstall" | "trace" | "upgrade" | "remove" | "self_update";

export interface InstalledFont {
  name: string;
  names: Record<string, string>;
}

export const api = {
  listApps: () => invoke<Inventory>("list_apps"),
  msiLocations: () => invoke<[id: string, folder: string][]>("msi_locations"),
  /** Which installed program each file, shortcut or folder belongs to; nothing is run or changed. */
  identify: (paths: string[]) => invoke<Identified[]>("identify", { paths }),
  /** Results arrive as `dir-size` events; the promise settles when the whole pass is done. */
  dirSizes: (pass: number, items: [id: string, folder: string][]) => invoke<void>("dir_sizes", { pass, items }),
  openFolder: (path: string) => invoke<void>("open_folder", { path }),
  openUrl: (url: string) => invoke<void>("open_url", { url }),
  appVersion: () => invoke<string>("app_version"),
  clipboardText: () => invoke<string>("clipboard_text"),
  aiAsk: (question: Question, lang: string) => invoke<Answer>("ai_ask", { question, lang }),
  checkUpdate: () => invoke<Release | null>("check_update"),
  /** Downloads the release last offered, or the rest of it, and checks it; `update-progress` tells how far it is. */
  updateDownload: () => invoke<void>("update_download"),
  updateStop: () => invoke<void>("update_stop"),
  /** Does not come back when it works: this window closes and the new version starts. */
  updateInstall: (stuckText: string) => invoke<void>("update_install", { stuckText }),
  /** What became of an update, told once. */
  updateOutcome: () => invoke<["updated" | "rolled_back" | "not_installed", string] | null>("update_outcome"),
  openRegistry: (keyPath: string) => invoke<void>("open_registry", { keyPath }),
  systemTool: (name: string) => invoke<void>("system_tool", { name }),
  installedFonts: () => invoke<InstalledFont[]>("installed_fonts"),
  /** In percent. The smallest window size follows it. */
  setZoom: (percent: number) => invoke<void>("set_zoom", { percent }),
  loadPrefs: () => invoke<Record<string, unknown> | null>("load_prefs"),
  savePrefs: (prefs: unknown) => invoke<void>("save_prefs", { prefs }),
  aiKeySaved: () => invoke<boolean>("ai_key_saved"),
  aiKeySet: (key: string) => invoke<void>("ai_key_set", { key }),
  aiKeyClear: () => invoke<void>("ai_key_clear"),
  /** The provider as entered; with an empty `apiKey` the stored key is used, if the address is the one it was stored for. */
  aiModels: (provider: AiDraft) => invoke<{ baseUrl: string; models: AiModel[] }>("ai_models", { provider }),
  aiTrial: (provider: AiDraft) => invoke<{ milliseconds: number; well_formed: boolean }>("ai_trial", { provider }),
  aiProblem: (baseUrl: string, model: string) => invoke<string | null>("ai_problem", { baseUrl, model }),
  saveTextFile: (path: string, contents: string) => invoke<void>("save_text_file", { path, contents }),
  /** Looks for programs that no list has in a folder, or the one a file is in; `unlisted-progress` tells how far it is. */
  unlistedSearch: (path: string, exclude: string[]) => invoke<UnlistedReport>("unlisted_search", { path, exclude }),
  unlistedStop: () => invoke<void>("unlisted_stop"),
  uninstallRun: (id: string, modify: boolean, quiet: boolean) =>
    invoke<RunResult>("uninstall_run", { id, modify, quiet }),
  quietSupport: (ids: string[]) => invoke<boolean[]>("quiet_support", { ids }),
  installerOf: (id: string) => invoke<InstallerInfo | null>("installer_of", { id }),
  installerHint: (path: string) => invoke<InstallerInfo>("installer_hint", { path }),
  updatesList: () => invoke<UpdatesReport>("updates_list"),
  proxyState: () => invoke<{ system: string | null; password_saved: boolean; winget: WingetProxy }>("proxy_state"),
  /** An empty password removes the stored one. */
  proxyPassword: (password: string) => invoke<void>("proxy_password", { password }),
  /** Goes through the proxy as entered; without a password the stored one is used if it belongs to it. */
  proxyTrial: (settings: Prefs["proxy"], password: string) => invoke<ProxyTrial>("proxy_trial", { settings, password }),
  wingetProxy: (allowed: boolean) => invoke<WingetProxy>("winget_proxy", { allowed }),
  /** Installs updates of the last check, one after another; `upgrade-event` tells how it goes. */
  upgradeRun: (ids: string[], retry: boolean) => invoke<void>("upgrade_run", { ids, retry }),
  /** Saves copies of the newer versions without installing them; told and stopped like `upgradeRun`. */
  packageSave: (ids: string[], folder: string) => invoke<void>("package_save", { ids, folder }),
  /** Fails with the reason when downloads cannot be kept below this folder. */
  downloadsCheck: (folder: string) => invoke<void>("downloads_check", { folder }),
  downloadsOverview: (folder: string) => invoke<{ folder: string; files: number; size_kb: number }>("downloads_overview", { folder }),
  /** Deletes what RID downloaded and nothing else: all of it, or what is older than `days`. */
  downloadsClean: (days: number | null) => invoke<Cleaned>("downloads_clean", { days }),
  /** Starts no further update; `now` also ends the one at hand. */
  upgradeStop: (now: boolean) => invoke<void>("upgrade_stop", { now }),
  /** The packages vcpkg would rebuild for these updates. */
  vcpkgPlan: (ids: string[]) => invoke<string[]>("vcpkg_plan", { ids }),
  /** Stops the activity if it is the one running. */
  cancelTask: (activity: Activity) => invoke<void>("cancel_task", { activity }),
  quitAnyway: () => invoke<void>("quit_anyway"),
  scanLeftovers: (ids: string[]) => invoke<Leftover[]>("scan_leftovers", { ids }),
  scanOrphans: () => invoke<OrphanReport>("scan_orphans"),
  removeOrphans: (targets: Target[], permanent: boolean) => invoke<Report>("remove_orphans", { targets, permanent }),
  processes: (ids: string[]) => invoke<Proc[]>("processes", { ids }),
  killProcesses: (ids: string[], pids: number[]) => invoke<string[]>("kill_processes", { ids, pids }),
  removeLeftovers: (label: string, ids: string[], targets: Target[], permanent: boolean) =>
    invoke<Report>("remove_leftovers", { label, ids, targets, permanent }),
  repoUrl: "https://github.com/Buggo404/RID-Uninstaller",
  downloadsUrl: "https://github.com/Buggo404/RID-Uninstaller/releases/latest",
  removeEntries: (label: string, ids: string[]) => invoke<Report>("remove_entries", { label, ids }),
  quarantineList: () => invoke<BatchInfo[]>("quarantine_list"),
  quarantineRestore: (id: string) => invoke<string[]>("quarantine_restore", { id }),
  quarantinePurge: (id: string) => invoke<string[]>("quarantine_purge", { id }),
  quarantinePurgeOld: (days: number | null) => invoke<number>("quarantine_purge_old", { days }),
  startupList: () => invoke<StartupItem[]>("startup_list"),
  startupSetEnabled: (source: StartupSource, name: string, enabled: boolean) =>
    invoke<void>("startup_set_enabled", { source, name, enabled }),
  startupDelete: (source: StartupSource, name: string) => invoke<void>("startup_delete", { source, name }),
  startupAdd: (to: string, name: string, exe: string, args: string) =>
    invoke<void>("startup_add", { to, name, exe, arguments: args }),
  traceRun: (path: string, args: string) => invoke<TraceResult>("trace_run", { path, arguments: args }),
  traceSave: (appId: string | null, customName: string | null, dependents: string[], append: boolean) =>
    invoke<void>("trace_save", { appId, customName, dependents, append }),
  traceRevert: () => invoke<Report>("trace_revert"),
  traceGet: (id: string) => invoke<TraceRecord | null>("trace_get", { id }),
  traceForget: (id: string) => invoke<void>("trace_forget", { id }),
  launchRequest: () => invoke<LaunchRequest | null>("launch_request"),
  contextMenuEnabled: () => invoke<boolean>("context_menu_enabled"),
  setContextMenu: (enabled: boolean, traceLabel: string, uninstallLabel: string) =>
    invoke<void>("set_context_menu", { enabled, traceLabel, uninstallLabel }),
};

/** What the model is asked about; the facts themselves are collected by the backend. */
export type Question =
  | { feature: "program"; id: string }
  | { feature: "startup"; title: string; command: string; exe: string; company: string; source: string; status: string }
  | { feature: "leftover"; app_id: string; target: Target; evidence: string; size_kb: number; documents: number };

export interface Answer {
  summary: string;
  verdict: "safe" | "caution" | "keep" | "unknown";
  confidence: "high" | "medium" | "low";
  points: string[];
}

export type LaunchRequest =
  | { kind: "trace"; path: string }
  | { kind: "uninstall"; paths: string[] }
  | { kind: "startup" }
  | { kind: "store_apps" };

export interface Identified {
  path: string;
  /** What a shortcut leads to. */
  target: string | null;
  /** One id without a `reason` is the answer; otherwise these are suggestions. */
  app_ids: string[];
  reason: "missing" | "target_missing" | "unreadable" | "unsupported" | "shell_entry" | "system" | "not_installed" | "contains" | null;
}

export interface TraceResult {
  items: Target[];
  dropped: number;
  /** Registry keys written to the settings of the administrator who approved the setup; not recorded. */
  other_account: number;
  new_apps: App[];
}

export interface TraceRecord {
  app_id: string;
  name: string;
  created: number;
  items: Target[];
  dependents: string[];
}

export type TraceEvent = { pid: number } & (
  | { kind: "created"; path: string; dir: boolean }
  | { kind: "deleted"; path: string }
  | { kind: "renamed"; from: string; to: string }
  | { kind: "key_created" | "key_deleted"; key: string }
  | { kind: "value_set" | "value_deleted"; key: string; name: string }
  | { kind: "process_started"; image: string; followed: boolean }
  | { kind: "process_exited" }
);

export type StartupSource =
  | "hklm_run"
  | "hklm_run32"
  | "hklm_run_once"
  | "hklm_run_once32"
  | "hkcu_run"
  | "hkcu_run_once"
  | "folder_user"
  | "folder_common"
  | "task"
  | "store_app";

export interface StartupItem {
  source: StartupSource;
  name: string;
  title: string;
  command: string;
  exe: string;
  company: string;
  status: "running" | "not_running" | "disabled" | "invalid";
  can_disable: boolean;
  is_32bit: boolean;
}

export interface RunResult {
  exit_code: number;
  cancelled: boolean;
  still_installed: boolean;
}

export type Target =
  | { kind: "dir"; path: string }
  | { kind: "file"; path: string }
  | { kind: "reg_key"; key: string }
  | { kind: "reg_value"; key: string; name: string }
  | { kind: "service"; name: string }
  | { kind: "task"; path: string };

export type Evidence =
  | "install_location"
  | "uninstaller_folder"
  | "shortcut"
  | "name_match"
  | "publisher_and_name"
  | "uninstall_entry"
  | "runs_from_folder"
  | "installer_record"
  | "traced"
  | "rule"
  | "registration"
  | "usage_record";

export interface Leftover {
  app_id: string;
  target: Target;
  evidence: Evidence;
  certain: boolean;
  size_kb: number;
  documents: number;
}

export type OrphanCategory =
  | "shortcut"
  | "startup"
  | "task"
  | "service"
  | "uninstall_entry"
  | "folder"
  | "registry"
  | "store_data"
  | "steam"
  | "msi_cache"
  | "dev_cache";

export type OrphanReason =
  | "broken_shortcut"
  | "startup_target_missing"
  | "task_target_missing"
  | "service_binary_missing"
  | "uninstall_entry_broken"
  | "folder_empty"
  | "folder_no_owner"
  | "folder_previous_program"
  | "registry_no_owner"
  | "store_data_unregistered"
  | "steam_folder_unowned"
  | "msi_cache_orphan"
  | "dev_cache";

export interface Orphan {
  id: string;
  target: Target;
  label: string;
  category: OrphanCategory;
  reason: OrphanReason;
  /** Selected by default: only broken references are preselected. */
  certain: boolean;
  /** 0..100 confidence that nothing installed or alive owns this item. */
  score: number;
  size_kb: number;
  documents: number;
  last_modified: string | null;
  related: string | null;
  contains_executable: boolean;
}

export interface OrphanReport {
  items: Orphan[];
  warnings: string[];
  scanned_roots: number;
  duration_ms: number;
}

/** A program that is missing from every list, found by its uninstaller (see `unlisted.rs`). */
export interface Unlisted {
  app: App;
  kind: "inno" | "nsis" | "other";
  uninstaller: string;
  folder: string;
  /** The folder also holds something else, so it is never offered as a leftover. */
  shared: boolean;
  /** Folders in it with programs of their own. */
  inside: string[];
  /** Why it is only shown; `related` is the folder or program this is about. */
  blocked: "moved" | "no_log" | "shared" | "inside_program" | "unsupported" | null;
  related: string;
  /** Windows will ask for an administrator. */
  admin: boolean;
  modified: string | null;
}

export interface UnlistedReport {
  root: string;
  items: Unlisted[];
  folders: number;
  unreadable: number;
  /** Uninstallers of programs that are in the list already. */
  listed: number;
  stopped: boolean;
}

export interface Proc {
  pid: number;
  path: string;
}

export interface Report {
  batch: string | null;
  log: { target: Target; ok: boolean; message: string }[];
  pending_reboot: string[];
}

export interface AiModel {
  id: string;
  /** Context length in tokens, where the provider tells it. */
  context: number | null;
}

/** Whether WinGet may be told a proxy: an administrator has to allow it once. */
export type WingetProxy = "allowed" | "not_allowed" | "too_old" | "missing";

export interface ProxyTrial {
  /** `null` when the way is direct. */
  address: string | null;
  ip: string;
  country: string;
  city: string;
  provider: string;
  milliseconds: number;
  sites: { name: string; milliseconds: number | null }[];
}

export type AiDraft = Prefs["ai"] & { apiKey: string };

/** Backend messages that the window puts in the user's language. */
const knownMessages: [string, MsgKey][] = [
  ["offline mode: the RID server is not contacted", "err.offline"],
  ["Administrator rights were not granted.", "err.declined"],
  ["needs administrator rights", "err.needsAdmin"],
  ["this program has no uninstaller", "err.noUninstaller"],
  ["another task is still running", "launch.busy"],
  ["no upgrade command for this package", "err.noUpgrade"],
  ["this update could not be found again", "err.updateGone"],
  ["vcpkg gave no plan for this upgrade", "err.noPlan"],
  ["this folder does not exist", "err.noFolder"],
  ["choose a folder on a drive of this computer", "err.badPlace"],
  ["this folder belongs to Windows", "err.windowsFolder"],
  ["this program has changed since it was found", "err.foundChanged"],
  ["the download folder is a link to another place", "err.folderLink"],
  ["the download folder cannot be written to", "err.folderWrite"],
  ["the update could not be downloaded", "err.updNetwork"],
  ["the downloaded update is not the published file", "err.updMismatch"],
  ["the portable archive does not have the expected contents", "err.updMismatch"],
  ["the program's folder cannot be written to", "err.updFolder"],
  ["the installer was not started", "err.updInstaller"],
  ["proxy-incomplete", "proxy.incomplete"],
  ["proxy-unreachable", "proxy.unreachable"],
  ["proxy-refused", "proxy.refused"],
  ["proxy-no-internet", "proxy.noInternet"],
  ["could not be terminated", "err.kill"],
  ["something already exists at the original location", "err.restoreExists"],
  ["the record names a file outside the quarantine", "err.restoreRecord"],
  ["the record names a place outside your profile", "err.restoreRecord"],
  ["the record names a key outside your registry", "err.restoreRecord"],
  ["the saved registry data names keys outside its store", "err.restoreRecord"],
  ["invalid file name in the record", "err.restoreRecord"],
  ["saved by an earlier version in a folder others could change; restore this item by hand if you trust it", "err.restoreLegacy"],
];

/** The administrator prompt was answered with no: asking again for the next item would only repeat it. */
export const isDeclined = (message: string) => message === knownMessages[0][0];

/** Why the user's own AI provider did not answer: the backend's code in words, and below it what the provider said. */
export function aiReason(raw: string): string {
  const [code, ...detail] = raw.split("\n");
  const known: Record<string, MsgKey> = {
    "ai-unavailable": "ai.unavailable",
    "ai-busy": "ai.busy",
    "ai-refused": "ai.refused",
    "ai-not-found": "ai.notFound",
    "ai-limited": "ai.limited",
    "ai-no-connection": "ai.noConnection",
    "ai-timed-out": "ai.timedOut",
    "ai-cut-off": "ai.cutOff",
    "ai-no-room": "ai.noRoom",
    "ai-no-list": "ai.noList",
  };
  const said = known[code] ? t(known[code]) : code.startsWith("the AI provider") ? t("prefs.aiInvalid") : t("ai.failed", code);
  return [said, ...detail].join("\n").trim();
}

export function localMessage(message: string): string {
  const known = knownMessages.find(([text]) => message === text);
  return known ? t(known[1]) : message;
}

/** "<item>: <reason>", with the reason in the user's language if it is a known one. */
export function localProblem(problem: string): string {
  const known = knownMessages.find(([text]) => problem.endsWith(`: ${text}`));
  return known ? problem.slice(0, -known[0].length) + t(known[1]) : problem;
}

export interface BatchInfo {
  id: string;
  label: string;
  created: number;
  items: number;
  size_kb: number;
  /** Where the record is kept: the user's own store, the administrators-only one, or a 0.2 portable copy's. */
  store: "user" | "machine" | "legacy";
}

export function targetText(t: Target): string {
  if (t.kind === "dir" || t.kind === "file") return t.path;
  if (t.kind === "reg_key") return t.key;
  if (t.kind === "reg_value") return `${t.key} → ${t.name}`;
  if (t.kind === "task") return t.path;
  return t.name;
}

export function iconUrl(source: string): string {
  const hex = Array.from(new TextEncoder().encode(source), (b) => b.toString(16).padStart(2, "0")).join("");
  return convertFileSrc(hex, "icon");
}

/** A program's icon: the one it names, else that of the main program in its folder, else Installer's own (MSI products) or the one Windows gives programs without any. */
export function appIcon(a: App): string {
  const generic = a.is_msi ? "MsiExec.exe" : "%SystemRoot%\\System32\\shell32.dll,2";
  return iconUrl([a.icon, a.install_location, generic].filter(Boolean).join("|"));
}

export function formatSize(kb: number | null | undefined): string {
  if (!kb) return "";
  if (kb < 1024) return `${kb} KB`;
  if (kb < 1024 * 1024) return `${(kb / 1024).toFixed(1)} MB`;
  return `${(kb / 1024 / 1024).toFixed(2)} GB`;
}

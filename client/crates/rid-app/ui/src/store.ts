import { listen } from "@tauri-apps/api/event";
import { computed, reactive, ref, watch } from "vue";
import {
  type App,
  type Category,
  type Inventory,
  type Orphan,
  type OrphanCategory,
  type SourceName,
  type SourceReport,
  type StartupItem,
  type TraceRecord,
  type UpdateItem,
  api,
  appIcon,
  localMessage,
  canSave,
} from "./api";
import { t } from "./i18n";
import { prefs } from "./prefs";
import { confirmBox, notify } from "./ui";
import { type Task, type UpgradeEvent, applyEvent, finished, newTask, reset, retryable } from "./upgradeTasks";

// shortcut: a fixed window of days, make it a preference if people ask for another.
const RECENT_DAYS = 7;

export type View = "uninstaller" | "startup" | "updates" | "leftovers";
export type ListCategory = Category | "recent" | "all";
export type JobMode = "uninstall" | "modify" | "force" | "entry";

export interface Row {
  app: App;
  depth: number;
  kids: number;
  open: boolean;
}

export const view = ref<View>("uninstaller");
export const inv = ref<Inventory>({ apps: [], warnings: [] });
export const loading = ref(true);
/** How many size-measuring passes are running. */
export const sizing = ref(0);
export const category = ref<ListCategory>("apps");
export const filter = ref("");
export const selected = reactive(new Set<string>());
/// `itemized`: programs found for something dropped on the window or picked in Explorer. Always confirmed,
/// run in the given order, with the outcome of each shown.
export const job = ref<{ mode: JobMode; apps: App[]; itemized?: boolean } | null>(null);
/// Files, shortcuts and folders to find the programs of; `shell` when Explorer's menu sent them.
export const dropped = ref<{ paths: string[]; shell?: boolean } | null>(null);
/// The install-and-trace dialog: `null` closed, otherwise open (optionally appending to a program).
export const tracing = ref<{ appendTo?: App; path?: string } | null>(null);
export const tracedView = ref<TraceRecord | null>(null);

/** The page chosen in Preferences; to be called once those are read. */
export function openStartPage() {
  const page = prefs.startPage;
  if (page === "updates" || page === "startup" || page === "leftovers") view.value = page;
  else category.value = page;
}

/** Parents whose expand state differs from the default set in preferences. */
const toggled = reactive(new Set<string>());

// Sizes measured in earlier runs are shown at once and corrected as the new pass reports.
const SIZES_KEY = "rid.sizes";
function savedSizes(): [string, number][] {
  try {
    return Object.entries(JSON.parse(localStorage.getItem(SIZES_KEY) ?? "{}")).filter((e): e is [string, number] => typeof e[1] === "number");
  } catch {
    return [];
  }
}
const sizes = reactive(new Map<string, number>(savedSizes()));

/** Resolves once the program list is not being read. */
export const listReady = () =>
  new Promise<void>((resolve) => {
    if (!loading.value) return resolve();
    const stop = watch(loading, (on) => {
      if (on) return;
      stop();
      resolve();
    });
  });

export const sizeOf = (a: App): number | null => a.size_kb ?? sizes.get(a.id) ?? null;

const byId = computed(() => new Map(inv.value.apps.map((a) => [a.id, a])));

const childrenOf = computed(() => {
  const map = new Map<string, App[]>();
  for (const a of inv.value.apps) {
    if (a.parent && byId.value.has(a.parent)) map.set(a.parent, [...(map.get(a.parent) ?? []), a]);
  }
  return map;
});

export function isRecent(a: App): boolean {
  const cutoff = new Date(Date.now() - RECENT_DAYS * 864e5).toISOString().slice(0, 10);
  return a.category !== "hidden" && !!a.install_date && a.install_date >= cutoff;
}

export const recentCount = computed(() => inv.value.apps.filter(isRecent).length);

function compare(a: App, b: App): number {
  const { key, desc } = prefs.sort;
  let r: number;
  if (key === "size") r = (sizeOf(a) ?? -1) - (sizeOf(b) ?? -1);
  else if (key === "date") r = (a.install_date ?? "").localeCompare(b.install_date ?? "");
  else r = a[key].localeCompare(b[key], undefined, { sensitivity: "base", numeric: true });
  if (r === 0) r = a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true });
  return desc ? -r : r;
}

const query = computed(() => filter.value.trim().toLowerCase());
const matches = (a: App) => !query.value || a.name.toLowerCase().includes(query.value) || a.publisher.toLowerCase().includes(query.value);
const inCategory = (a: App) => category.value === "all" || (category.value === "recent" ? isRecent(a) : a.category === category.value);
/** Has a row of its own rather than one below its parent's. */
const onTop = (a: App) => !(a.parent && byId.value.has(a.parent));
const kidsOf = (a: App) => (prefs.showUpdates ? (childrenOf.value.get(a.id) ?? []) : []);

/** How many programs of the other categories the search would find, by category. */
export const elsewhere = computed(() => {
  const found = new Map<Category, number>();
  if (!query.value) return found;
  for (const a of inv.value.apps) {
    if (onTop(a) && !inCategory(a) && (matches(a) || kidsOf(a).some(matches))) found.set(a.category, (found.get(a.category) ?? 0) + 1);
  }
  return found;
});

export const rows = computed<Row[]>(() => {
  const q = query.value;
  const out: Row[] = [];
  const top = inv.value.apps.filter((a) => inCategory(a) && onTop(a));
  for (const app of top.sort(compare)) {
    const kids = kidsOf(app);
    const hits = q ? kids.filter(matches) : kids;
    if (!matches(app) && !(q && hits.length)) continue;
    const open =
      kids.length > 0 &&
      (prefs.updates === "always" ||
        (q !== "" && hits.length > 0) ||
        (prefs.updates === "expanded") !== toggled.has(app.id));
    out.push({ app, depth: 0, kids: kids.length, open });
    if (open) for (const kid of [...hits].sort(compare)) out.push({ app: kid, depth: 1, kids: 0, open: false });
  }
  return out;
});

export const selection = computed(() => rows.value.map((r) => r.app).filter((a) => selected.has(a.id)));
export const current = computed(() => (selection.value.length === 1 ? selection.value[0] : null));
/** Set by picking a first program for several; looking at one by a click on its row does not. */
export const pickedFirst = ref(false);
/** Several programs are being picked: a click on a row adds it or takes it out, and nothing picked is lost by it. */
export const picking = computed(() => selection.value.length > 1 || (pickedFirst.value && selection.value.length === 1));
export function clearPicks() {
  selected.clear();
  pickedFirst.value = false;
}
export function unpick(apps: App[]) {
  for (const a of apps) selected.delete(a.id);
  if (!selected.size) pickedFirst.value = false;
}
export const totalKb = computed(() => rows.value.reduce((sum, r) => sum + (sizeOf(r.app) ?? 0), 0));

export function setOpen(row: Row, open: boolean) {
  if (row.kids === 0 || prefs.updates === "always" || row.open === open) return;
  if (toggled.has(row.app.id)) toggled.delete(row.app.id);
  else toggled.add(row.app.id);
}

let generation = 0;

void listen<[string, number]>("dir-size", ({ payload: [id, kb] }) => sizes.set(id, kb));

/** Installers often leave EstimatedSize out; those folders are measured in the background. */
async function measure(gen: number, apps: App[]) {
  const items = apps.filter((a) => a.size_kb == null && a.install_location).map((a): [string, string] => [a.id, a.install_location]);
  if (!items.length) return;
  sizing.value++;
  try {
    await api.dirSizes(gen, items);
  } finally {
    sizing.value--;
    if (gen === generation) localStorage.setItem(SIZES_KEY, JSON.stringify(Object.fromEntries(sizes)));
  }
}

export async function refresh() {
  const gen = ++generation;
  loading.value = true;
  try {
    inv.value = await api.listApps();
  } finally {
    loading.value = false;
  }
  const ids = new Set(inv.value.apps.map((a) => a.id));
  // The list comes without update badges; those of the last check still hold, except for programs now gone.
  for (const [id, item] of [...upgradeOf]) {
    const app = byId.value.get(id);
    if (app) app.update = item.available;
    else {
      upgradeOf.delete(id);
      upgrades.items = upgrades.items.filter((u) => u.id !== item.id);
    }
  }
  for (const id of [...selected]) if (!ids.has(id)) selected.delete(id);
  for (const id of [...sizes.keys()]) if (!ids.has(id)) sizes.delete(id);

  // Neither is awaited: the list is usable as soon as it is loaded.
  measure(gen, inv.value.apps).catch(console.error);
  api
    .msiLocations()
    .then((found) => {
      if (gen !== generation) return;
      const filled: App[] = [];
      for (const [id, folder] of found) {
        const app = byId.value.get(id);
        if (!app) continue;
        app.install_location = folder;
        filled.push(app);
      }
      return measure(gen, filled);
    })
    .catch(console.error);
}

export function start(mode: JobMode) {
  if (selection.value.length) job.value = { mode, apps: selection.value };
}

/** Display order of the leftover groups; mirrored by the backend sort. */
export const orphanCategories: OrphanCategory[] = [
  "shortcut",
  "startup",
  "task",
  "service",
  "uninstall_entry",
  "folder",
  "registry",
  "store_data",
  "steam",
  "msi_cache",
  "dev_cache",
];

/** Global leftover scan: remnants of programs that are no longer installed. */
export const leftovers = reactive({
  items: [] as Orphan[],
  warnings: [] as string[],
  scanning: false,
  scanned: false,
  /** Why the last scan failed. */
  error: "",
  durationMs: 0,
  scannedRoots: 0,
  /** Which group the list shows; `all` shows every group. */
  group: "all" as OrphanCategory | "all",
});

/** Ticked leftovers, kept here so switching views does not lose the selection. */
export const orphanChecked = reactive(new Set<string>());

export const orphanTotalKb = computed(() => leftovers.items.reduce((sum, item) => sum + item.size_kb, 0));

export async function refreshOrphans() {
  if (leftovers.scanning) return;
  leftovers.scanning = true;
  try {
    const report = await api.scanOrphans().catch((e) => {
      leftovers.error = String(e);
      throw e;
    });
    leftovers.error = "";
    const first = !leftovers.scanned;
    const before = new Set(orphanChecked);
    leftovers.items = report.items;
    leftovers.warnings = report.warnings;
    leftovers.durationMs = report.duration_ms;
    leftovers.scannedRoots = report.scanned_roots;
    leftovers.scanned = true;
    // Only broken references are ticked on the first scan; later scans keep the selection
    // of rows that still exist, so a failed removal stays ticked for another try.
    orphanChecked.clear();
    for (const item of report.items) {
      if (first ? item.certain : before.has(item.id)) orphanChecked.add(item.id);
    }
  } finally {
    leftovers.scanning = false;
  }
}

export type StartupGroup = "all" | "registry" | "folder" | "tasks" | "store";

export const startup = reactive({
  items: [] as StartupItem[],
  group: "all" as StartupGroup,
  loading: false,
  /** Read at least once (an empty list counts), and why the last read failed. */
  loaded: false,
  error: "",
  adding: false,
});

export function startupGroupOf(item: StartupItem): StartupGroup {
  if (item.source === "task") return "tasks";
  if (item.source === "store_app") return "store";
  return item.source.startsWith("folder") ? "folder" : "registry";
}

let startupRun: Promise<void> | null = null;

/** Reads the startup entries; a read already under way is shared rather than started twice. */
export function refreshStartup(): Promise<void> {
  if (startupRun) return startupRun;
  startup.loading = true;
  startupRun = (async () => {
    try {
      startup.items = await api.startupList();
      startup.loaded = true;
      startup.error = "";
    } catch (e) {
      startup.error = String(e);
      throw e;
    } finally {
      startup.loading = false;
      startupRun = null;
    }
  })();
  return startupRun;
}

/** Packages with a newer version, from every package manager the machine has. */
export const upgrades = reactive({
  items: [] as UpdateItem[],
  /** What each source said to the last check, and which ones have not answered yet. */
  sources: [] as SourceReport[],
  pending: [] as SourceName[],
  /** Update id to the id of the program whose icon stands for it. */
  looks: new Map<string, string>(),
  wingetDirect: false,
  loading: false,
  /** Checked at least once (finding nothing counts), and why the last check failed. */
  checked: false,
  error: "",
});

/** The icon of the program an update is for; empty when there is none. */
export function iconOf(id: string): string {
  const app = byId.value.get(upgrades.looks.get(id) ?? "");
  return app ? appIcon(app) : "";
}
const taskFor = (u: UpdateItem) => newTask(u, iconOf(u.id));

/** Sources nothing is known from. One that is not installed is no gap, except WinGet, which comes with Windows. */
export const silentSources = computed(() => upgrades.sources.filter((s) => s.state === "failed" || (s.state === "missing" && s.source === "winget")));

/** The update that belongs to an installed program, so the program list can install it. */
export const upgradeOf = reactive(new Map<string, UpdateItem>());

// Made once: `localeCompare` with options makes a new one for every pair.
const collator = new Intl.Collator(undefined, { sensitivity: "base", numeric: true });
export const byText = (a: string, b: string) => collator.compare(a, b);
const byName = (a: UpdateItem, b: UpdateItem) => byText(a.name, b.name);
const uniqueUpdates = (list: UpdateItem[]) => [...new Map(list.map((u) => [u.id, u])).values()].sort(byName);

/** The last run of updates, kept until it is dismissed: pages can be switched while it goes on. */
export const upgradeJob = reactive({
  running: false,
  /** Installing newer versions, or only saving copies of them. */
  kind: "upgrade" as "upgrade" | "save",
  /** Told to stop; the package at hand may still be finishing. */
  stopping: false,
  tasks: [] as Task[],
});

/** vcpkg rebuilds whatever depends on a package too. That is shown first; the ids left are those agreed to. */
async function agreed(ids: string[]): Promise<string[]> {
  const vcpkg = ids.filter((id) => id.startsWith("VCPKG:"));
  if (!vcpkg.length) return ids;
  const rest = ids.filter((id) => !vcpkg.includes(id));
  const plan = await api.vcpkgPlan(vcpkg).catch((e) => notify(localMessage(String(e))).then(() => null));
  if (!plan) return rest;
  const shown = plan.length > 20 ? [...plan.slice(0, 20), `… +${plan.length - 20}`] : plan;
  return (await confirmBox(t("upd.vcpkgPlan", plan.length, shown.join("\n")))) ? ids : rest;
}

async function runUpgrades(tasks: Task[], retry: boolean) {
  Object.assign(upgradeJob, { running: true, stopping: false });
  let unlisten = () => {};
  try {
    unlisten = await listen<UpgradeEvent>("upgrade-event", ({ payload }) => applyEvent(upgradeJob.tasks, payload, Date.now()));
    const ids = tasks.map((x) => x.id);
    await (upgradeJob.kind === "save" ? api.packageSave(ids, prefs.downloadFolder) : api.upgradeRun(ids, retry));
  } catch (e) {
    // It never started, or ended without a word about these.
    for (const x of upgradeJob.tasks) if (!finished(x)) Object.assign(x, { state: "not_run", message: String(e) });
  } finally {
    unlisten();
    Object.assign(upgradeJob, { running: false, stopping: false });
    // Versions have changed: both lists are read again.
    if (upgradeJob.kind === "upgrade") {
      const gone = new Set(upgradeJob.tasks.filter((x) => x.state === "done" || x.state === "current").map((x) => x.id));
      upgrades.items = upgrades.items.filter((u) => !gone.has(u.id));
      // A check begun before the updates knows nothing of them, so it does not count as this one.
      await updateRun?.catch(() => {});
      await Promise.all([refreshUpdates().catch(console.error), refresh().catch(console.error)]);
    }
  }
}

/** Installs `items` one after another. */
export async function upgradePackages(items: UpdateItem[]) {
  if (!items.length || upgradeJob.running) return;
  const ids = await agreed(items.map((u) => u.id));
  if (!ids.length || upgradeJob.running) return;
  Object.assign(upgradeJob, { kind: "upgrade", tasks: items.filter((u) => ids.includes(u.id)).map(taskFor) });
  await runUpgrades(upgradeJob.tasks, false);
}

/** Saves copies of the newer versions, after asking: installing them later downloads them once more. */
export async function savePackages(items: UpdateItem[]) {
  const able = items.filter(canSave);
  if (!able.length || upgradeJob.running) return;
  const { folder } = await api.downloadsOverview(prefs.downloadFolder);
  if (!(await confirmBox(t("dl.saveAsk", able.length, folder))) || upgradeJob.running) return;
  Object.assign(upgradeJob, { kind: "save", tasks: able.map(taskFor) });
  await runUpgrades(upgradeJob.tasks, false);
}

/** Tries again what did not get done; the backend first checks what still needs it. */
export async function retryUpgrades() {
  if (upgradeJob.running) return;
  const again = upgradeJob.tasks.filter(retryable).map((x) => x.id);
  const ids = upgradeJob.kind === "save" ? again : await agreed(again);
  const tasks = upgradeJob.tasks.filter((x) => ids.includes(x.id));
  if (!tasks.length || upgradeJob.running) return;
  tasks.forEach(reset);
  await runUpgrades(tasks, true);
}
let updateRun: Promise<void> | null = null;

/** Checks every source at once. Each one is shown as soon as it answers, and the badges in the
 * program list are filled in from the same check. */
export function refreshUpdates(): Promise<void> {
  if (updateRun) return updateRun;
  updateRun = (async () => {
    upgrades.loading = true;
    // What the last check found stays, and can be chosen, until its source has answered again.
    upgrades.sources = [];
    upgrades.pending = ["winget", "scoop", "chocolatey", "npm", "pip", "cargo", "dotnet", "vcpkg"];
    let unlisten = () => {};
    try {
      unlisten = await listen<[SourceReport, UpdateItem[], [string, string][]]>("updates-source", ({ payload: [said, found, looks] }) => {
        upgrades.sources.push(said);
        upgrades.pending = upgrades.pending.filter((s) => s !== said.source);
        for (const [id, app] of looks) upgrades.looks.set(id, app);
        const others = upgrades.items.filter((u) => u.source !== said.source);
        if (found.length || others.length !== upgrades.items.length) upgrades.items = uniqueUpdates([...others, ...found]);
      });
      const report = await api.updatesList().catch((e) => {
        upgrades.error = String(e);
        throw e;
      });
      upgrades.checked = true;
      upgrades.error = "";
      upgrades.items = uniqueUpdates(report.updates);
      upgrades.sources = report.sources;
      upgrades.wingetDirect = report.winget_direct;
      upgrades.looks = new Map([...upgrades.looks, ...report.looks]);
      const apps = new Map(inv.value.apps.map((a) => [a.id, a]));
      for (const app of apps.values()) app.update = null;
      upgradeOf.clear();
      for (const [id, item] of report.badges) {
        upgradeOf.set(id, item);
        const app = apps.get(id);
        if (app) app.update = item.available;
      }
    } finally {
      upgrades.loading = false;
      upgrades.pending = [];
      updateRun = null;
      unlisten();
    }
  })();
  return updateRun;
}

/* Locating a search result: which page shows it, and which row there is to be brought into view. */

export type SpotKind = "app" | "startup" | "update" | "leftover";

/** The row a page should select and scroll to; `seq` makes locating the same row twice count twice. */
export const spotlight = ref<{ kind: SpotKind; id: string; seq: number } | null>(null);
let spotSeq = 0;

export const startupKey = (i: StartupItem) => `${i.source}|${i.name}`;

/**
 * Opens the page that has the row and asks it to show it. Page filters are cleared so the row is not
 * hidden, display preferences are left alone; a program under a collapsed parent has its parent opened
 * for this session only. Returns false when the row is gone.
 */
export function locate(kind: SpotKind, id: string): boolean {
  if (kind === "app") {
    const app = byId.value.get(id);
    if (!app) return false;
    const parent = app.parent ? byId.value.get(app.parent) : undefined;
    // Child rows only show under their parent; with them switched off the parent stands for them.
    const shown = parent && !prefs.showUpdates ? parent : app;
    view.value = "uninstaller";
    if (category.value !== "all") category.value = shown.category;
    if (parent && shown === app && prefs.updates !== "always" && (prefs.updates === "expanded") === toggled.has(parent.id)) {
      if (toggled.has(parent.id)) toggled.delete(parent.id);
      else toggled.add(parent.id);
    }
    id = shown.id;
  } else if (kind === "startup") {
    if (!startup.items.some((i) => startupKey(i) === id)) return false;
    view.value = "startup";
    startup.group = "all";
  } else if (kind === "update") {
    if (!upgrades.items.some((u) => u.id === id)) return false;
    view.value = "updates";
  } else {
    if (!leftovers.items.some((o) => o.id === id)) return false;
    view.value = "leftovers";
    leftovers.group = "all";
  }
  filter.value = "";
  spotlight.value = { kind, id, seq: ++spotSeq };
  return true;
}

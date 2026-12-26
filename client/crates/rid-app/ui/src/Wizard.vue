<script setup lang="ts">
import { save } from "@tauri-apps/plugin-dialog";
import { computed, onMounted, ref } from "vue";
import { report as showError } from "./actions";
import { type App, type Leftover, type Proc, type Report, api, appIcon, formatSize, isDeclined, localMessage, localProblem, targetText } from "./api";
import { t } from "./i18n";
import { prefs } from "./prefs";
import { type Run, exitText, newRun, runInOrder } from "./runs";
import { type JobMode, sizeOf } from "./store";
import { asking, showMenu } from "./ui";

const props = defineProps<{ mode: JobMode; apps: App[]; itemized?: boolean }>();
/** `left`: the programs that were tried and are still there. */
const emit = defineEmits<{ close: [changed: boolean, left: string[]] }>();

type Step = "confirm" | "running" | "results" | "force" | "ask" | "failed" | "scanning" | "review" | "removing" | "done";

const dialog = ref<HTMLDialogElement>();
const step = ref<Step>("confirm");
const understood = ref(false);
const dontAsk = ref(false);
const remember = ref(false);
const runningName = ref("");
const failed = ref<App[]>([]);
const scanIds = ref<string[]>([]);
const found = ref<(Leftover & { checked: boolean })[]>([]);
const procs = ref<Proc[]>([]);
const result = ref<Report | null>(null);
/// Per program: can it be uninstalled without its uninstaller showing anything?
const silent = ref<boolean[]>([]);
let changed = false;

/// Itemized: which programs are to be uninstalled, and what became of each.
const chosen = ref(props.apps.map((a) => a.id));
const runs = ref<Run[]>([]);
const stopRest = ref(false);
const done = computed(() => runs.value.filter((r) => r.state === "done"));
const unfinished = computed(() => runs.value.filter((r) => r.state !== "done"));
/// Tried and still there; what never ran, for want of administrator rights too, is not offered for forced removal.
const forceable = computed(() => runs.value.filter((r) => (r.state === "failed" && !isDeclined(r.message)) || r.state === "cancelled"));

/// The programs this is about: skipped ones drop out, and leftovers are only those of what was removed.
const about = ref<string[]>(props.apps.map((a) => a.name));
const many = computed(() => about.value.length > 1);
const first = computed(() => about.value[0]);
const label = computed(() => (many.value ? `${first.value} +${about.value.length - 1}` : first.value));

const title = computed(() => {
  const n = about.value.length;
  if (step.value === "force") return forceable.value.length > 1 ? t("wiz.forceMany", forceable.value.length) : t("wiz.forceOne", forceable.value[0].name);
  if (step.value !== "confirm" && props.mode !== "force") return label.value;
  if (props.mode === "force") return many.value ? t("wiz.forceMany", n) : t("wiz.forceOne", first.value);
  if (props.mode === "entry") return many.value ? t("wiz.entryMany", n) : t("wiz.entryOne", first.value);
  return many.value ? t("wiz.uninstallMany", n) : t("wiz.uninstallOne", first.value);
});

const isFile = (l: Leftover) => l.target.kind === "dir" || l.target.kind === "file";
const isUsage = (l: Leftover) => l.evidence === "usage_record";
const groups = computed(() => {
  const files = found.value.filter(isFile);
  const usage = found.value.filter(isUsage);
  const registry = found.value.filter((l) => !isFile(l) && !isUsage(l));
  return [
    { title: t("wiz.files", files.length), items: files, note: "" },
    { title: t("wiz.registry", registry.length), items: registry, note: "" },
    { title: t("wiz.usage", usage.length), items: usage, note: t("wiz.usageNote") },
  ];
});
const fileKb = computed(() => found.value.filter(isFile).reduce((sum, l) => sum + l.size_kb, 0));
const failures = computed(() => result.value?.log.filter((l) => !l.ok) ?? []);
const left = () => (props.mode === "entry" && failures.value.length ? props.apps.map((a) => a.id) : [...failed.value.map((a) => a.id), ...unfinished.value.map((r) => r.id)]);
const busy = computed(() => ["running", "removing", "scanning"].includes(step.value));

function close() {
  dialog.value?.close();
}

/// Any backend failure ends the wizard with the error shown; nothing continues on a guess.
async function guarded(work: () => Promise<void>) {
  try {
    await work();
  } catch (e) {
    showError(e);
    close();
  }
}

const runAll = (modify: boolean) =>
  guarded(async () => {
    step.value = "running";
    const done: string[] = [];
    // Silent ones first; those that need attention come last so the unattended part finishes on its own.
    const queue = props.apps.map((app, i) => ({ app, quiet: prefs.quietUninstall && silent.value[i] === true }));
    queue.sort((a, b) => Number(b.quiet) - Number(a.quiet));
    for (const { app, quiet } of queue) {
      runningName.value = app.name;
      const r = await api.uninstallRun(app.id, modify, quiet);
      changed = true;
      if (r.still_installed || r.cancelled) failed.value.push(app);
      else done.push(app.id);
    }
    if (modify) return close();
    scanIds.value = done;
    if (failed.value.length) step.value = "failed";
    else afterUninstall();
  });

/** Dropped programs: in the order they came, each keeping its own outcome. Also runs the retry. */
const runItemized = () =>
  guarded(async () => {
    step.value = "running";
    stopRest.value = false;
    procs.value = [];
    await runInOrder(
      runs.value,
      (run) => {
        runningName.value = run.name;
        changed = true;
        const quiet = prefs.quietUninstall && silent.value[props.apps.findIndex((a) => a.id === run.id)] === true;
        return api.uninstallRun(run.id, false, quiet);
      },
      () => stopRest.value,
      isDeclined,
    );
    if (runs.value.length === 1 && done.value.length) return leaveResults();
    step.value = "results";
    // Files in use are the usual reason an uninstaller gives up.
    if (unfinished.value.length) procs.value = await api.processes(unfinished.value.map((r) => r.id));
  });

/** Only what was really uninstalled goes on to the search for leftovers. */
function leaveResults() {
  procs.value = [];
  scanIds.value = done.value.map((r) => r.id);
  if (done.value.length) about.value = done.value.map((r) => r.name);
  afterUninstall();
}

function forceItemized() {
  const all = [...done.value, ...forceable.value];
  procs.value = [];
  scanIds.value = all.map((r) => r.id);
  about.value = all.map((r) => r.name);
  scan();
}

const runDetail = (r: Run) =>
  [
    localMessage(r.message),
    r.exitCode === null ? "" : t("run.exit", exitText(r.exitCode)),
    r.stillInstalled === null ? "" : t(r.stillInstalled ? "run.still" : "run.gone"),
  ]
    .filter(Boolean)
    .join(" · ");

function afterUninstall() {
  if (!scanIds.value.length || prefs.wizard === "off") return close();
  if (prefs.wizard === "auto") return scan();
  step.value = "ask";
}

function answer(yes: boolean) {
  if (remember.value) prefs.wizard = yes ? "auto" : "off";
  if (yes) scan();
  else close();
}

const scan = () =>
  guarded(async () => {
    step.value = "scanning";
    const ids = scanIds.value;
    found.value = (await api.scanLeftovers(ids)).map((l) => ({ ...l, checked: l.certain }));
    procs.value = await api.processes(ids);
    step.value = found.value.length ? "review" : "done";
  });

const kill = () =>
  guarded(async () => {
    const ids = step.value === "results" ? unfinished.value.map((r) => r.id) : scanIds.value;
    const problems = await api.killProcesses(ids, procs.value.map((p) => p.pid));
    if (problems.length) showError(problems.map(localProblem).join("\n"));
    procs.value = await api.processes(ids);
  });

const finish = () =>
  guarded(async () => {
    step.value = "removing";
    const targets = found.value.filter((l) => l.checked).map((l) => l.target);
    result.value = await api.removeLeftovers(label.value, scanIds.value, targets, prefs.permanentDelete);
    changed = true;
    step.value = "done";
  });

const removeEntries = () =>
  guarded(async () => {
    step.value = "removing";
    result.value = await api.removeEntries(label.value, props.apps.map((a) => a.id));
    changed = true;
    step.value = "done";
  });

function confirm() {
  if (props.itemized) {
    const apps = props.apps.filter((a) => chosen.value.includes(a.id));
    about.value = apps.map((a) => a.name);
    runs.value = apps.map(newRun);
    return runItemized();
  }
  if (dontAsk.value) prefs.confirmUninstall = false;
  if (props.mode === "uninstall") return runAll(false);
  if (props.mode === "entry") return removeEntries();
  scanIds.value = props.apps.map((a) => a.id);
  scan();
}

function forceFailed() {
  scanIds.value = [...scanIds.value, ...failed.value.map((a) => a.id)];
  scan();
}

function askLeftover(l: Leftover, e: MouseEvent) {
  const { app_id, target, evidence, size_kb, documents } = l;
  const question = { feature: "leftover" as const, app_id, target, evidence, size_kb, documents };
  showMenu(e, [{ label: t("act.askAi"), run: () => (asking.value = { title: targetText(target), question }) }]);
}

function setGroup(items: { checked: boolean }[], checked: boolean) {
  for (const item of items) item.checked = checked;
}

async function saveLog() {
  const path = await save({ defaultPath: `${first.value}_UninstallLog.log`, filters: [{ name: t("wiz.logFilter"), extensions: ["log", "txt"] }] });
  if (!path || !result.value) return;
  const lines = result.value.log.map((l) => `${l.ok ? "OK    " : "FAILED"} ${l.target.kind.padEnd(9)} ${targetText(l.target)}  (${l.message})`);
  const pending = result.value.pending_reboot.map((p) => `REBOOT ${p}`);
  api.saveTextFile(path, [label.value, new Date().toISOString(), "", ...lines, ...pending, ""].join("\r\n")).catch(showError);
}

async function exportXml() {
  const path = await save({ defaultPath: `${first.value}_Traces.xml`, filters: [{ name: t("wiz.xmlFilter"), extensions: ["xml"] }] });
  if (!path) return;
  const esc = (s: string) => s.replace(/[&<>"]/g, (c) => `&#${c.charCodeAt(0)};`);
  const items = found.value.map(
    (l) => `  <Item kind="${l.target.kind}" evidence="${l.evidence}" selected="${l.checked}" sizeKB="${l.size_kb}">${esc(targetText(l.target))}</Item>`,
  );
  const xml = `<?xml version="1.0" encoding="UTF-8"?>\n<Leftovers program="${esc(label.value)}">\n${items.join("\n")}\n</Leftovers>\n`;
  api.saveTextFile(path, xml).catch(showError);
}

onMounted(() =>
  guarded(async () => {
    dialog.value?.showModal();
    if (props.mode === "modify") return void runAll(true);
    if (props.mode !== "uninstall") return;
    silent.value = await api.quietSupport(props.apps.map((a) => a.id));
    // Only an ordinary uninstall can skip its question; force removal and entry removal always ask.
    if (!prefs.confirmUninstall && !props.itemized && step.value === "confirm") confirm();
  }),
);
</script>

<template>
  <dialog ref="dialog" class="dialog wizard" aria-labelledby="wizard-title" @cancel="busy && $event.preventDefault()" @close="emit('close', changed, left())">
    <h2 id="wizard-title">{{ title }}</h2>

    <template v-if="step === 'confirm'">
      <ul v-if="itemized" class="app-cards">
        <li v-for="(a, i) in apps" :key="a.id">
          <label class="check drop-app">
            <input v-model="chosen" type="checkbox" :value="a.id" :aria-label="a.name" />
            <img class="app-icon" :src="appIcon(a)" alt="" />
            <span class="drop-head">
              <span class="app-card-name">{{ a.name }}</span>
              <span class="drop-path">{{ [a.publisher, a.version, formatSize(sizeOf(a))].filter(Boolean).join(" · ") }}</span>
              <span v-if="a.install_location" class="drop-path">{{ a.install_location }}</span>
            </span>
            <span v-if="prefs.quietUninstall && silent[i] === false" class="chip">{{ t("wiz.needsYou") }}</span>
          </label>
        </li>
      </ul>
      <ul v-else class="app-cards">
        <li v-for="(a, i) in apps" :key="a.id">
          <img class="app-icon" :src="appIcon(a)" alt="" />
          <span class="app-card-name">{{ a.name }}</span>
          <span v-if="mode === 'uninstall' && prefs.quietUninstall && silent[i] === false" class="chip">{{ t("wiz.needsYou") }}</span>
          <span class="app-card-meta">{{ [a.version, formatSize(a.size_kb)].filter(Boolean).join(" · ") }}</span>
        </li>
      </ul>
      <p v-if="mode === 'entry'" class="note">{{ t("wiz.entryInfo") }}</p>
      <template v-else-if="mode === 'force'">
        <p class="note">{{ t("wiz.forceInfo") }}</p>
        <label class="check"><input v-model="understood" type="checkbox" /> {{ t("wiz.forceCheck") }}</label>
      </template>
      <div class="dialog-buttons">
        <span v-if="itemized && many" class="note">{{ t("run.order") }}</span>
        <label v-else-if="mode === 'uninstall' && !itemized" class="check"><input v-model="dontAsk" type="checkbox" /> {{ t("wiz.dontAsk") }}</label>
        <span class="spacer"></span>
        <button type="button" class="btn" @click="close">{{ t("btn.cancel") }}</button>
        <button type="button" class="btn danger" autofocus :disabled="(mode === 'force' && !understood) || (itemized && !chosen.length)" @click="confirm">
          {{ itemized && many ? t("run.start", chosen.length) : mode === "uninstall" ? t("wiz.uninstall") : t("btn.yes") }}
        </button>
      </div>
    </template>

    <template v-else-if="step === 'running'">
      <p role="status">{{ t(mode === "modify" ? "wiz.modifying" : "wiz.running", runningName) }}</p>
      <div class="progress" role="progressbar"><i></i></div>
      <ul v-if="runs.length > 1" class="app-cards">
        <li v-for="r in runs" :key="r.id">
          <span class="app-card-name">{{ r.name }}</span>
          <span class="chip" :class="{ safe: r.state === 'done', warn: r.state === 'failed' || r.state === 'cancelled' }">{{ t(`run.${r.state}`) }}</span>
        </li>
      </ul>
      <div class="dialog-buttons">
        <span class="note">{{ t("wiz.runningInfo") }}</span>
        <span class="spacer"></span>
        <button v-if="runs.some((r) => r.state === 'waiting')" type="button" class="btn" :disabled="stopRest" @click="stopRest = true">{{ t("run.stopRest") }}</button>
        <button type="button" class="btn" :title="t('wiz.cancelInfo')" @click="api.cancelTask('uninstall')">{{ t("wiz.cancelRun") }}</button>
      </div>
    </template>

    <template v-else-if="step === 'results'">
      <p role="status">{{ t("run.summary", done.length, runs.length) }}</p>
      <ul class="app-cards">
        <li v-for="r in runs" :key="r.id">
          <span class="drop-head">
            <span class="app-card-name">{{ r.name }}</span>
            <span v-if="runDetail(r)" class="drop-path">{{ runDetail(r) }}</span>
          </span>
          <span class="chip" :class="{ safe: r.state === 'done', warn: r.state === 'failed' || r.state === 'cancelled' }">{{ t(`run.${r.state}`) }}</span>
        </li>
      </ul>
      <div v-if="procs.length" class="notice" role="alert">
        <p>{{ t("run.procs") }}</p>
        <ul>
          <li v-for="p in procs" :key="p.pid">{{ p.path }} ({{ p.pid }})</li>
        </ul>
        <button type="button" class="btn" @click="kill">{{ t("wiz.kill") }}</button>
      </div>
      <div class="dialog-buttons">
        <button v-if="forceable.length" type="button" class="btn" @click="(understood = false), (step = 'force')">{{ t("run.force") }}</button>
        <span class="spacer"></span>
        <button v-if="unfinished.length" type="button" class="btn" @click="runItemized">{{ t("run.retry", unfinished.length) }}</button>
        <button type="button" class="btn primary" autofocus @click="leaveResults">{{ t(done.length && prefs.wizard !== "off" ? "run.next" : "btn.close") }}</button>
      </div>
    </template>

    <template v-else-if="step === 'force'">
      <ul class="app-cards">
        <li v-for="r in forceable" :key="r.id">
          <span class="app-card-name">{{ r.name }}</span>
        </li>
      </ul>
      <p class="note">{{ t("wiz.forceInfo") }}</p>
      <label class="check"><input v-model="understood" type="checkbox" /> {{ t("wiz.forceCheck") }}</label>
      <div class="dialog-buttons">
        <span class="spacer"></span>
        <button type="button" class="btn" @click="step = 'results'">{{ t("btn.cancel") }}</button>
        <button type="button" class="btn danger" :disabled="!understood" @click="forceItemized">{{ t("btn.yes") }}</button>
      </div>
    </template>

    <template v-else-if="step === 'ask'">
      <p>{{ t("wiz.ask") }}</p>
      <div class="dialog-buttons">
        <label class="check"><input v-model="remember" type="checkbox" /> {{ t("wiz.remember") }}</label>
        <span class="spacer"></span>
        <button type="button" class="btn" @click="answer(false)">{{ t("btn.no") }}</button>
        <button type="button" class="btn primary" autofocus @click="answer(true)">{{ t("btn.yes") }}</button>
      </div>
    </template>

    <template v-else-if="step === 'failed'">
      <p>{{ t("wiz.failed", failed.map((a) => a.name).join(", ")) }}</p>
      <p class="note">{{ t("wiz.failedAsk") }}</p>
      <div class="dialog-buttons">
        <button type="button" class="btn" @click="forceFailed">{{ t("btn.yes") }}</button>
        <button type="button" class="btn primary" autofocus @click="afterUninstall">{{ t("btn.no") }}</button>
      </div>
    </template>

    <template v-else-if="step === 'scanning' || step === 'removing'">
      <p role="status">{{ t(step === "scanning" ? "wiz.scanning" : "wiz.removing") }}</p>
      <div class="progress" role="progressbar"><i></i></div>
    </template>

    <template v-else-if="step === 'review'">
      <p class="note">{{ t("wiz.review") }}</p>
      <div v-if="procs.length" class="notice" role="alert">
        <p>{{ t("wiz.procs") }}</p>
        <ul>
          <li v-for="p in procs" :key="p.pid">{{ p.path }} ({{ p.pid }})</li>
        </ul>
        <button type="button" class="btn" @click="kill">{{ t("wiz.kill") }}</button>
      </div>
      <div class="traces">
        <section v-for="g in groups" v-show="g.items.length" :key="g.title">
          <label class="check trace-group">
            <input
              type="checkbox"
              :checked="g.items.every((i) => i.checked)"
              :indeterminate="g.items.some((i) => i.checked) && !g.items.every((i) => i.checked)"
              @change="setGroup(g.items, ($event.target as HTMLInputElement).checked)"
            />
            {{ g.title }}
          </label>
          <p v-if="g.note" class="note trace-note">{{ g.note }}</p>
          <label v-for="(l, i) in g.items" :key="i" class="trace" @contextmenu.prevent.stop="askLeftover(l, $event)">
            <input v-model="l.checked" type="checkbox" />
            <span class="trace-path">
              <template v-if="l.target.kind === 'service'">{{ t("kind.service") }}: </template>
              <template v-else-if="l.target.kind === 'task'">{{ t("kind.task") }}: </template>{{ targetText(l.target) }}
            </span>
            <span v-if="l.documents" class="chip warn">{{ t("wiz.documents", l.documents) }}</span>
            <span v-else class="chip" :class="{ warn: !l.certain }" :title="l.certain ? '' : t('wiz.uncertain')">{{ t(`ev.${l.evidence}`) }}</span>
            <span class="trace-size">{{ formatSize(l.size_kb) }}</span>
          </label>
        </section>
      </div>
      <div class="dialog-buttons">
        <span class="note">{{ t("wiz.summary", groups[0].items.length, formatSize(fileKb) || "0 KB", groups[1].items.length + groups[2].items.length) }}</span>
        <span class="spacer"></span>
        <button type="button" class="btn" @click="exportXml">{{ t("wiz.exportXml") }}</button>
        <button type="button" class="btn" @click="close">{{ t("btn.cancel") }}</button>
        <button type="button" class="btn danger" :disabled="!found.some((l) => l.checked)" @click="finish">{{ t("wiz.finish") }}</button>
      </div>
    </template>

    <template v-else>
      <p v-if="!result" role="status">{{ t("wiz.nothing") }}</p>
      <template v-else>
        <p role="status">{{ t("wiz.done", result.log.length - failures.length) }}</p>
        <div v-if="failures.length" class="notice" role="alert">
          <p>{{ t("wiz.doneFailed", failures.length) }}</p>
          <ul>
            <li v-for="(f, i) in failures" :key="i">{{ targetText(f.target) }}: {{ localMessage(f.message) }}</li>
          </ul>
        </div>
        <div v-if="result.pending_reboot.length" class="notice">
          <p>{{ t(result.batch ? "wiz.pending" : "wiz.pendingDelete") }}</p>
          <ul>
            <li v-for="p in result.pending_reboot" :key="p">{{ p }}</li>
          </ul>
        </div>
        <p v-if="result.batch" class="note">{{ t("wiz.undo") }}</p>
      </template>
      <div class="dialog-buttons">
        <button v-if="result" type="button" class="btn" @click="saveLog">{{ t("wiz.saveLog") }}</button>
        <span class="spacer"></span>
        <button type="button" class="btn primary" autofocus @click="close">{{ t("btn.close") }}</button>
      </div>
    </template>
  </dialog>
</template>

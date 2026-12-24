<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from "vue";
import { report } from "./actions";
import { api, formatSize, localMessage } from "./api";
import { t } from "./i18n";
import PackageIcon from "./PackageIcon.vue";
import { exitText } from "./runs";
import { retryUpgrades, upgradeJob } from "./store";
import { type Task, finished, retryable } from "./upgradeTasks";
import { useVirtual } from "./virtual";

/** The last run of updates: the one at work in full, all of them in a list, and what one of them printed. */
const saving = computed(() => upgradeJob.kind === "save");
const running = computed(() => upgradeJob.tasks.find((x) => x.state === "running"));
const well = (x: Task) => x.state === "done" || x.state === "current";
const counts = computed(() => {
  const n = { all: upgradeJob.tasks.length, open: 0, well: 0, bad: 0 };
  for (const x of upgradeJob.tasks) {
    if (!finished(x)) n.open++;
    else if (well(x)) n.well++;
    else n.bad++;
  }
  return n;
});
const count = computed(() => counts.value.well + counts.value.bad);

const folded = ref(false);
type Show = "all" | "open" | "well" | "bad";
const show = ref<Show>("all");
const pills = computed(() =>
  (
    [
      ["all", t("task.showAll"), counts.value.all],
      ["bad", t("task.showBad"), counts.value.bad],
      ["open", t("task.showOpen"), counts.value.open],
      ["well", t(saving.value ? "task.saved" : "task.done"), counts.value.well],
    ] as [Show, string, number][]
  ).filter(([key, , n]) => key === "all" || n > 0),
);
const shown = computed(() => {
  const want = pills.value.some(([key]) => key === show.value) ? show.value : "all";
  if (want === "all") return upgradeJob.tasks;
  return upgradeJob.tasks.filter((x) => (finished(x) ? (well(x) ? "well" : "bad") : "open") === want);
});

const ROW = 46;
const listEl = ref<HTMLElement>();
const rows = useVirtual(listEl, () => shown.value.length, () => ROW);
const visible = computed(() => shown.value.slice(rows.first, rows.last));
watch(show, () => listEl.value?.scrollTo(0, 0));
// The one at work is kept in sight, unless the pointer is in the list: then someone is reading it.
watch(
  () => running.value?.id,
  () => nextTick(() => listEl.value?.matches(":hover") || rows.reveal(shown.value.findIndex((x) => x.state === "running"))),
  { immediate: true },
);

const size = (bytes: number) => formatSize(Math.max(1, Math.round(bytes / 1024)));
const percent = (x: Task) => (x.progress ? Math.floor((x.progress.done * 100) / x.progress.total) : 0);
const overall = computed(() => (upgradeJob.tasks.length ? (count.value + (running.value ? percent(running.value) / 100 : 0)) / upgradeJob.tasks.length : 0));
const amount = (x: Task) => (x.progress ? [`${size(x.progress.done)} / ${size(x.progress.total)}`, x.speed ? `${size(x.speed)}/s` : ""].filter(Boolean).join(" · ") : "");
const stateText = (x: Task) => (x.progress ? t("upd.downloading") : saving.value && x.state === "done" ? t("task.saved") : saving.value && x.state === "running" ? t("task.saving") : t(`task.${x.state}`));
const detail = (x: Task) =>
  [
    localMessage(x.message),
    x.advice ? t(`adv.${x.advice}`) : "",
    x.state === "failed" && x.exitCode !== null ? t("run.exit", exitText(x.exitCode)) : "",
    x.reboot ? t("adv.finish_reboot") : "",
  ]
    .filter(Boolean)
    .join(" · ");
const GLYPHS: Partial<Record<Task["state"], string>> = {
  done: "M4 8.5l2.7 2.7L12 5.5",
  current: "M4 8.5l2.7 2.7L12 5.5",
  failed: "M8 4v5 M8 11.8v.2",
  cancelled: "M5 5l6 6 M11 5l-6 6",
  not_run: "M4.5 8h7",
};

/* How long the one at work has been at it: many installers say nothing, and this shows that time does pass. */
const now = ref(Date.now());
const clock = setInterval(() => running.value && (now.value = Date.now()), 1000);
onUnmounted(() => clearInterval(clock));
const seconds = computed(() => Math.max(0, Math.floor((now.value - (running.value?.startedAt ?? now.value)) / 1000)));
const elapsed = computed(() => {
  const s = seconds.value;
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
});

/* The log of one task; it stays at its end unless the user scrolled up in it. */
const reading = ref("");
const read = computed(() => upgradeJob.tasks.find((x) => x.id === reading.value));
const logEl = ref<HTMLElement>();
watch(
  () => (read.value ? [read.value.id, read.value.dropped + read.value.log.length] : []),
  ([id], [before]) => {
    const log = logEl.value;
    const follow = id !== before || !log || log.scrollHeight - log.scrollTop - log.clientHeight < 40;
    if (follow) nextTick(() => logEl.value && (logEl.value.scrollTop = logEl.value.scrollHeight));
  },
);

function stop(at_once: boolean) {
  upgradeJob.stopping = true;
  api.upgradeStop(at_once).catch(report);
}
</script>

<template>
  <section class="run" :class="{ folded }" :aria-label="t('upd.tasks')">
    <header class="run-head">
      <button type="button" class="icon-btn run-fold" :aria-expanded="!folded" :aria-label="t('upd.tasks')" :title="t('upd.tasks')" @click="folded = !folded">
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 6.5 8 10l3.5-3.5" /></svg>
      </button>
      <strong role="status">{{
        upgradeJob.running ? t(saving ? "dl.progress" : "upd.progress", count, upgradeJob.tasks.length) : t(saving ? "dl.result" : "upd.result", counts.well, upgradeJob.tasks.length)
      }}</strong>
      <span class="spacer"></span>
      <template v-if="upgradeJob.running">
        <button v-if="counts.open > 1" type="button" class="btn" :disabled="upgradeJob.stopping" @click="stop(false)">{{ t(saving ? "dl.stopRest" : "upd.stopRest") }}</button>
        <button type="button" class="btn" :title="saving ? undefined : t('upd.cancelInfo')" @click="stop(true)">{{ t("wiz.cancelRun") }}</button>
      </template>
      <template v-else>
        <button v-if="counts.bad" type="button" class="btn primary" @click="retryUpgrades().catch(report)">{{ t("run.retry", upgradeJob.tasks.filter(retryable).length) }}</button>
        <button type="button" class="btn" @click="upgradeJob.tasks = []">{{ t("btn.close") }}</button>
      </template>
      <div class="run-total" :class="{ over: !upgradeJob.running, bad: !upgradeJob.running && counts.bad }"><i :style="{ transform: `scaleX(${overall})` }"></i></div>
    </header>

    <div v-if="!folded" class="run-body">
      <article v-if="running" class="run-now">
        <PackageIcon :id="running.id" :source="running.source" :name="running.name" :icon="running.icon" />
        <div class="run-text">
          <div class="run-line">
            <strong :title="running.name">{{ running.name }}</strong>
            <span class="versions">{{ running.from }} <i>→</i> <b>{{ running.to }}</b></span>
          </div>
          <div class="progress" :class="{ known: running.progress }" role="progressbar" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="running.progress ? percent(running) : undefined" :aria-label="stateText(running)">
            <i :style="running.progress ? { width: `${percent(running)}%` } : undefined"></i>
          </div>
          <div class="run-line small">
            <span class="run-status" :title="running.status || running.log.at(-1)">{{ stateText(running) }}<template v-if="amount(running)"> · {{ amount(running) }}</template><template v-else-if="running.status || running.log.length"> · {{ running.status || running.log.at(-1) }}</template></span>
            <span class="run-time">{{ running.progress ? `${percent(running)}%` : elapsed }}</span>
          </div>
        </div>
      </article>
      <p v-if="running && !saving && !running.progress && seconds >= 15" class="note run-hint">{{ t("upd.mayAsk") }}</p>

      <div v-if="!read && upgradeJob.tasks.length > 1 && pills.length > 1" class="pills" role="group" :aria-label="t('upd.tasks')">
        <button v-for="[key, label, n] in pills" :key="key" type="button" class="pill" :aria-pressed="show === key" @click="show = key">{{ label }}<b>{{ n }}</b></button>
      </div>

      <div v-if="!read && (upgradeJob.tasks.length > 1 || !running)" ref="listEl" class="run-list" tabindex="0" @scroll.passive="rows.onScroll">
        <ul :style="{ height: `${shown.length * ROW}px`, paddingTop: `${rows.first * ROW}px` }">
          <li v-for="x in visible" :key="x.id" class="run-row" :class="x.state">
            <PackageIcon :id="x.id" :source="x.source" :name="x.name" :icon="x.icon" />
            <div class="run-text">
              <span class="run-name" :title="x.name">{{ x.name }}</span>
              <span class="run-sub" :title="detail(x)">{{ detail(x) || `${x.from} → ${x.to}` }}</span>
            </div>
            <button v-if="x.folder" type="button" class="link" :title="x.folder" @click="api.openFolder(x.folder).catch(report)">{{ t("dl.open") }}</button>
            <button v-if="x.log.length" type="button" class="link" @click="reading = x.id">{{ t("task.log") }}</button>
            <span class="run-state">
              <svg v-if="GLYPHS[x.state]" viewBox="0 0 16 16" aria-hidden="true"><path :d="GLYPHS[x.state]" /></svg>
              <i v-else-if="x.state === 'running'" class="spin" aria-hidden="true"></i>
              {{ stateText(x) }}
            </span>
          </li>
        </ul>
      </div>
      <button v-else-if="!read && running?.log.length" type="button" class="link run-alone" @click="reading = running.id">{{ t("task.log") }}</button>

      <div v-if="read" class="run-log">
        <div class="run-line small">
          <span>{{ read.name }}</span>
          <button type="button" class="icon-btn" :aria-label="t('btn.close')" @click="reading = ''"><svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" /></svg></button>
        </div>
        <pre ref="logEl" tabindex="0"><template v-if="read.dropped">{{ t("upd.dropped", read.dropped) }}
</template>{{ read.log.join("\n") }}</pre>
      </div>
    </div>
  </section>
</template>

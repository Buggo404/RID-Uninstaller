<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from "vue";
import { report } from "./actions";
import { api, formatSize, localMessage } from "./api";
import { t } from "./i18n";
import PackageIcon from "./PackageIcon.vue";
import { exitText } from "./runs";
import { retryUpgrades, upgradeJob } from "./store";
import { type Task, finished, retryable, share, stepsOf } from "./upgradeTasks";
import { useVirtual } from "./virtual";

/** The last run of updates: those at work in full, all of them in a list, and what one of them printed. */
const saving = computed(() => upgradeJob.kind === "save");
const running = computed(() => upgradeJob.tasks.filter((x) => x.state === "running"));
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
// The first one at work is kept in sight, unless the pointer is in the list: then someone is reading it.
watch(
  () => running.value[0]?.id,
  () => nextTick(() => listEl.value?.matches(":hover") || rows.reveal(shown.value.findIndex((x) => x.state === "running"))),
  { immediate: true },
);

const size = (bytes: number) => formatSize(Math.max(1, Math.round(bytes / 1024)));
const overall = computed(() => (upgradeJob.tasks.length ? upgradeJob.tasks.reduce((sum, x) => sum + share(x, saving.value), 0) / upgradeJob.tasks.length : 0));
const amount = (x: Task) => (x.progress ? [`${size(x.progress.done)} / ${size(x.progress.total)}`, x.speed ? `${size(x.speed)}/s` : ""].filter(Boolean).join(" · ") : "");
const working = (x: Task) => (x.phase === "preparing" ? (["winget", "pip", "chocolatey", "scoop"].includes(x.source) ? t("phase.preparing") : t(saving.value ? "task.saving" : "task.running")) : t(`phase.${x.phase}`));
const stateText = (x: Task) => (x.state === "running" ? working(x) : saving.value && x.state === "done" ? t("task.saved") : t(`task.${x.state}`));
/** What is under way in words: the amount while something is known to be loaded, else what the tool last said. */
const doing = (x: Task) => amount(x) || (x.phase === "queued" ? "" : x.status || x.log.at(-1) || "");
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

/* How long each has been at it: many installers say nothing, and this shows that time does pass. */
const now = ref(Date.now());
const clock = setInterval(() => running.value.length && (now.value = Date.now()), 1000);
onUnmounted(() => clearInterval(clock));
const since = (at: number | null) => Math.max(0, Math.floor((now.value - (at ?? now.value)) / 1000));
const elapsed = (x: Task) => `${Math.floor(since(x.startedAt) / 60)}:${String(since(x.startedAt) % 60).padStart(2, "0")}`;
/** An installer that takes this long may be waiting for an answer in a window of its own. */
const mayAsk = computed(() => !saving.value && running.value.some((x) => x.percent === null && x.phase !== "downloading" && x.phase !== "queued" && since(x.phaseAt) >= 15));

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
      <div v-if="running.length" class="run-cards" :class="{ many: running.length > 1 }">
        <article v-for="x in running" :key="x.id" class="run-now">
          <PackageIcon :id="x.id" :source="x.source" :name="x.name" :icon="x.icon" />
          <div class="run-text">
            <div class="run-line">
              <strong :title="x.name">{{ x.name }}</strong>
              <span class="versions" :title="`${x.from} → ${x.to}`">{{ x.from }} <i>→</i> <b>{{ x.to }}</b></span>
            </div>
            <div class="steps" :class="{ queued: x.phase === 'queued' }">
              <div v-for="s in stepsOf(x, saving)" :key="s.key" class="step" :class="s.state">
                <div class="bar" :class="{ busy: s.state === 'now' && s.percent === null }" role="progressbar" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="s.percent ?? undefined" :aria-label="t(`step.${s.key}`)">
                  <i :style="s.percent === null ? undefined : { transform: `scaleX(${s.percent / 100})` }"></i>
                </div>
                <span class="step-name">
                  <svg v-if="s.state === 'done'" viewBox="0 0 16 16" aria-hidden="true"><path d="M4 8.5l2.7 2.7L12 5.5" /></svg>
                  {{ t(`step.${s.key}`) }}<b v-if="s.state === 'now' && s.percent !== null">{{ s.percent }}%</b>
                </span>
              </div>
            </div>
            <div class="run-line small">
              <span class="run-status" :title="x.status || x.log.at(-1)">{{ working(x) }}<template v-if="doing(x)"> · {{ doing(x) }}</template></span>
              <span class="run-time">{{ elapsed(x) }}</span>
            </div>
          </div>
        </article>
      </div>
      <p v-if="mayAsk" class="note run-hint">{{ t("upd.mayAsk") }}</p>

      <div v-if="!read && upgradeJob.tasks.length > 1 && pills.length > 1" class="pills" role="group" :aria-label="t('upd.tasks')">
        <button v-for="[key, label, n] in pills" :key="key" type="button" class="pill" :aria-pressed="show === key" @click="show = key">{{ label }}<b>{{ n }}</b></button>
      </div>

      <div v-if="!read && (upgradeJob.tasks.length > 1 || !running.length)" ref="listEl" class="run-list" tabindex="0" @scroll.passive="rows.onScroll">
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
              {{ stateText(x) }}<template v-if="x.state === 'running' && x.percent !== null"> {{ x.percent }}%</template>
            </span>
          </li>
        </ul>
      </div>
      <button v-else-if="!read && running[0]?.log.length" type="button" class="link run-alone" @click="reading = running[0].id">{{ t("task.log") }}</button>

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

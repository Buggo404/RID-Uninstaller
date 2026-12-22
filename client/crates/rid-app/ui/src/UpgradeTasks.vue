<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import { report } from "./actions";
import { api, formatSize, localMessage } from "./api";
import { t } from "./i18n";
import { exitText } from "./runs";
import { retryUpgrades, upgradeJob } from "./store";
import { type Task, finished, retryable } from "./upgradeTasks";

/** The updates of the last run: which one is at work, how far it is, what it printed and what became of it. */
const open = ref(new Set<string>());
const root = ref<HTMLElement>();
const count = computed(() => upgradeJob.tasks.filter(finished).length);
const saving = computed(() => upgradeJob.kind === "save");
const stateText = (x: Task) => (x.progress ? t("upd.downloading") : saving.value && x.state === "done" ? t("task.saved") : saving.value && x.state === "running" ? t("task.saving") : t(`task.${x.state}`));
const failed = computed(() => upgradeJob.tasks.filter(retryable).length);
const succeeded = computed(() => upgradeJob.tasks.filter((x) => x.state === "done" || x.state === "current").length);

function toggle(id: string) {
  if (open.value.has(id)) open.value.delete(id);
  else open.value.add(id);
}

const size = (bytes: number) => formatSize(Math.max(1, Math.round(bytes / 1024)));
const percent = (x: Task) => (x.progress ? Math.floor((x.progress.done * 100) / x.progress.total) : 0);
const downloading = (x: Task) =>
  x.progress
    ? [`${percent(x)}%`, `${size(x.progress.done)} / ${size(x.progress.total)}`, x.speed ? `${size(x.speed)}/s` : ""].filter(Boolean).join(" · ")
    : "";
const detail = (x: Task) =>
  [
    localMessage(x.message),
    x.state === "failed" && x.exitCode !== null ? t("run.exit", exitText(x.exitCode)) : "",
    x.advice ? t(`adv.${x.advice}`) : "",
    x.reboot ? t("adv.finish_reboot") : "",
  ]
    .filter(Boolean)
    .join(" · ");
const tone = (x: Task) => ({ safe: x.state === "done" || x.state === "current", warn: x.state === "failed" || x.state === "cancelled" });

// The one at work is kept in sight, and an open log at its end unless the user scrolled up in it.
const running = computed(() => upgradeJob.tasks.find((x) => x.state === "running"));
watch(
  () => running.value?.id,
  () => nextTick(() => root.value?.querySelector(".upd-task.running")?.scrollIntoView({ block: "nearest" })),
);
watch(
  () => (running.value ? running.value.dropped + running.value.log.length : 0),
  () => {
    const log = root.value?.querySelector<HTMLElement>(".upd-task.running .upd-log");
    if (log && log.scrollHeight - log.scrollTop - log.clientHeight < 40) nextTick(() => (log.scrollTop = log.scrollHeight));
  },
);
</script>

<template>
  <section ref="root" class="upd-tasks" :aria-label="t('upd.tasks')">
    <div class="upd-head">
      <strong role="status">{{
        upgradeJob.running
          ? t(saving ? "dl.progress" : "upd.progress", count, upgradeJob.tasks.length)
          : t(saving ? "dl.result" : "upd.result", succeeded, upgradeJob.tasks.length)
      }}</strong>
      <span class="spacer"></span>
      <template v-if="upgradeJob.running">
        <button v-if="upgradeJob.tasks.length - count > 1" type="button" class="btn" :disabled="upgradeJob.stopping" @click="(upgradeJob.stopping = true), api.upgradeStop(false).catch(report)">
          {{ t(saving ? "dl.stopRest" : "upd.stopRest") }}
        </button>
        <button type="button" class="btn" :title="saving ? undefined : t('upd.cancelInfo')" @click="(upgradeJob.stopping = true), api.upgradeStop(true).catch(report)">{{ t("wiz.cancelRun") }}</button>
      </template>
      <template v-else>
        <button v-if="failed" type="button" class="btn primary" @click="retryUpgrades().catch(report)">{{ t("run.retry", failed) }}</button>
        <button type="button" class="btn" @click="upgradeJob.tasks = []">{{ t("btn.close") }}</button>
      </template>
    </div>
    <p v-if="upgradeJob.running && !saving" class="note">{{ t("upd.mayAsk") }}</p>
    <ul>
      <li v-for="x in upgradeJob.tasks" :key="x.id" class="upd-task" :class="{ running: x.state === 'running' }">
        <div class="upd-row">
          <button type="button" class="upd-toggle" :aria-expanded="open.has(x.id)" :disabled="!x.log.length" :title="t('upd.log')" @click="toggle(x.id)">
            <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M6 4l4 4-4 4" /></svg>
            <span class="app-card-name">{{ x.name }}</span>
          </button>
          <span class="app-card-meta">{{ x.from }} → {{ x.to }}</span>
          <span class="chip" :class="tone(x)">{{ stateText(x) }}</span>
        </div>
        <template v-if="x.state === 'running'">
          <div v-if="x.progress" class="progress known" role="progressbar" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="percent(x)">
            <i :style="{ width: `${percent(x)}%` }"></i>
          </div>
          <div v-else class="progress" role="progressbar"><i></i></div>
          <p class="note upd-line">{{ downloading(x) || x.status || x.log.at(-1) || "" }}</p>
        </template>
        <p v-else-if="detail(x)" class="note">{{ detail(x) }}</p>
        <p v-if="x.folder" class="note"><button type="button" class="link" :title="x.folder" @click="api.openFolder(x.folder).catch(report)">{{ t("dl.open") }}</button></p>
        <pre v-if="open.has(x.id)" class="upd-log" tabindex="0"><template v-if="x.dropped">{{ t("upd.dropped", x.dropped) }}
</template>{{ x.log.join("\n") }}</pre>
      </li>
    </ul>
  </section>
</template>

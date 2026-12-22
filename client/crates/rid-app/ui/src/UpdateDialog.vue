<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { report } from "./actions";
import { api, formatSize } from "./api";
import { t } from "./i18n";
import { downloadOwnUpdate, installOwnUpdate, own } from "./selfUpdate";

/** RID's own update: what is new, the download, and the installation. Closing it lets a download go on. */
const emit = defineEmits<{ close: [] }>();
const dialog = ref<HTMLDialogElement>();
const release = computed(() => own.release!);
const percent = computed(() => (own.meter.progress ? Math.floor((own.meter.progress.done * 100) / own.meter.progress.total) : null));
const size = (bytes: number) => formatSize(Math.max(1, Math.round(bytes / 1024)));
const line = computed(() => {
  const { progress, speed } = own.meter;
  if (!progress) return t("upd.downloading");
  return [`${percent.value}%`, `${size(progress.done)} / ${size(progress.total)}`, speed ? `${size(speed)}/s` : ""].filter(Boolean).join(" · ");
});

async function go() {
  // Closed meanwhile: the update waits in the sidebar until it is wanted.
  if ((await downloadOwnUpdate()) && dialog.value?.open) await installOwnUpdate();
}

onMounted(() => dialog.value?.showModal());
</script>

<template>
  <dialog ref="dialog" class="dialog update" aria-labelledby="update-title" @close="emit('close')">
    <h2 id="update-title">{{ t("upd.title", release.version) }}</h2>
    <p v-if="release.notes" class="update-notes">{{ release.notes }}</p>
    <p v-if="release.failed && own.phase === 'offered'" class="note">{{ t("upd.failedBefore") }}</p>
    <p v-if="own.phase === 'offered' && !own.error" class="note">{{ t(release.manual ? "upd.manual" : release.portable ? "upd.portableHow" : "upd.how") }}</p>
    <template v-if="own.phase === 'downloading'">
      <div class="progress" :class="{ known: percent !== null }" role="progressbar" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="percent ?? undefined">
        <i :style="percent === null ? undefined : { width: `${percent}%` }"></i>
      </div>
      <p class="note">{{ line }}</p>
    </template>
    <p v-if="own.phase === 'installing'" class="note" role="status">{{ t("upd.installing") }}</p>
    <p v-if="own.phase === 'ready' && !own.error" class="note" role="status">{{ t("upd.ready") }}</p>
    <p v-if="own.error" class="pref-error" role="alert">{{ own.error }}</p>
    <div class="dialog-buttons">
      <button v-if="!release.manual && own.phase !== 'installing'" type="button" class="link" @click="api.openUrl(api.downloadsUrl).catch(report)">{{ t("upd.byHand") }}</button>
      <span class="spacer"></span>
      <button v-if="own.phase === 'downloading'" type="button" class="btn" @click="api.updateStop().catch(report)">{{ t("upd.stop") }}</button>
      <button v-if="own.phase !== 'installing'" type="button" class="btn" @click="dialog?.close()">{{ t(own.phase === "downloading" ? "upd.background" : "upd.later") }}</button>
      <button v-if="release.manual" type="button" class="btn primary" autofocus @click="api.openUrl(api.downloadsUrl).catch(report)">{{ t("upd.byHand") }}</button>
      <button v-else-if="own.phase === 'offered' || own.phase === 'ready'" type="button" class="btn primary" autofocus @click="go">
        {{ t(own.phase === "ready" ? "upd.install" : own.error ? "upd.again" : "upd.now") }}
      </button>
    </div>
  </dialog>
</template>

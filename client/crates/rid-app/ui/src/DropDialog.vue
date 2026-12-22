<script setup lang="ts">
import { open } from "@tauri-apps/plugin-dialog";
import { computed, onMounted, ref } from "vue";
import { report } from "./actions";
import { type App, type Identified, api, appIcon } from "./api";
import { t } from "./i18n";
import { rank } from "./search";
import { inv, listReady } from "./store";

/** Finds the programs that dropped files, shortcuts and folders belong to, and asks where that is not clear. */
const props = defineProps<{ paths: string[] }>();
const emit = defineEmits<{ start: [apps: App[]]; close: [] }>();

interface Row {
  found: Identified;
  chosen: string[];
  /** Choosing from the installed programs by name. */
  picking: boolean;
  query: string;
}

const dialog = ref<HTMLDialogElement>();
const rows = ref<Row[]>([]);
const looking = ref(true);

const byId = computed(() => new Map(inv.value.apps.map((a) => [a.id, a])));
const appsOf = (ids: string[]) => ids.map((id) => byId.value.get(id)).filter((a): a is App => !!a);
const clear = (f: Identified) => !f.reason && f.app_ids.length === 1;
const baseName = (path: string) => path.replace(/\\+$/, "").split("\\").pop() || path;
const newRow = (found: Identified): Row => ({ found, chosen: clear(found) ? [...found.app_ids] : [], picking: false, query: "" });
/** In the order dropped; two shortcuts of one program are one program. */
const apps = computed(() => appsOf([...new Set(rows.value.flatMap((r) => r.chosen))]));

const matches = (row: Row) =>
  rank(row.query, inv.value.apps, (a) => ({ name: a.name, extra: [a.publisher, a.install_location] }), undefined, 6).map((r) => r.item);

function pick(row: Row, app: App) {
  row.chosen = [app.id];
  row.found = { ...row.found, app_ids: [app.id], reason: null };
  row.picking = false;
}

async function chooseFolder(row: Row) {
  const folder = await open({ directory: true });
  if (typeof folder !== "string") return;
  const [found] = await api.identify([folder]);
  Object.assign(row, newRow(found));
}

function go() {
  const chosen = apps.value;
  if (!chosen.length) return;
  emit("start", chosen);
}

onMounted(async () => {
  dialog.value?.showModal();
  try {
    await listReady();
    const found = await api.identify(props.paths);
    // Closed while looking: the answer is no longer wanted.
    if (!dialog.value?.open) return;
    rows.value = found.map(newRow);
    looking.value = false;
    if (found.every(clear) && apps.value.length) go();
  } catch (e) {
    report(e);
    dialog.value?.close();
  }
});
</script>

<template>
  <dialog ref="dialog" class="dialog wizard" aria-labelledby="drop-title" @close="emit('close')">
    <h2 id="drop-title">{{ t("drop.title") }}</h2>
    <template v-if="looking">
      <p role="status">{{ t("drop.looking") }}</p>
      <div class="progress" role="progressbar"><i></i></div>
    </template>
    <ul v-else class="app-cards drop-rows">
      <li v-for="(row, i) in rows" :key="i">
        <div class="drop-head">
          <span class="app-card-name">{{ baseName(row.found.path) }}</span>
          <span class="drop-path">{{ row.found.target ?? row.found.path }}</span>
        </div>
        <p v-if="row.found.reason" class="note">{{ t(`drop.why.${row.found.reason}`) }}</p>
        <p v-else-if="row.found.app_ids.length > 1" class="note">{{ t("drop.several") }}</p>
        <label v-for="a in appsOf(row.found.app_ids)" :key="a.id" class="check drop-app">
          <input v-model="row.chosen" type="checkbox" :value="a.id" />
          <img class="app-icon" :src="appIcon(a)" alt="" />
          <span class="app-card-name">{{ a.name }}</span>
          <span class="app-card-meta">{{ [a.publisher, a.version].filter(Boolean).join(" · ") }}</span>
        </label>
        <div v-if="!clear(row.found)" class="drop-actions">
          <button type="button" class="btn" @click="chooseFolder(row).catch(report)">{{ t("drop.folder") }}</button>
          <button type="button" class="btn" :aria-expanded="row.picking" @click="row.picking = !row.picking">{{ t("drop.fromList") }}</button>
        </div>
        <template v-if="row.picking">
          <input v-model="row.query" class="input" type="text" autocomplete="off" spellcheck="false" :aria-label="t('drop.fromList')" :placeholder="t('drop.search')" />
          <button v-for="a in matches(row)" :key="a.id" type="button" class="drop-match" @click="pick(row, a)">
            <img class="app-icon" :src="appIcon(a)" alt="" />
            <span class="app-card-name">{{ a.name }}</span>
            <span class="app-card-meta">{{ [a.publisher, a.version].filter(Boolean).join(" · ") }}</span>
          </button>
          <p v-if="row.query.trim() && !matches(row).length" class="note">{{ t("drop.noMatch") }}</p>
        </template>
      </li>
    </ul>
    <div class="dialog-buttons">
      <span class="note">{{ t("drop.safe") }}</span>
      <span class="spacer"></span>
      <button type="button" class="btn" @click="dialog?.close()">{{ t("btn.cancel") }}</button>
      <button v-if="!looking" type="button" class="btn primary" :disabled="!apps.length" @click="go">{{ t("drop.next", apps.length) }}</button>
    </div>
  </dialog>
</template>

<script setup lang="ts">
import { open } from "@tauri-apps/plugin-dialog";
import { computed, ref, nextTick } from "vue";
import { report } from "./actions";
import { type Unlisted, api, appIcon, formatSize } from "./api";
import { t } from "./i18n";
import { prefs } from "./prefs";
import { filter, job, searchUnlisted, unlisted } from "./store";
import { showMenu } from "./ui";

const selectedId = ref<string | null>(null);

const kindText = (f: Unlisted) => (f.kind === "inno" ? "Inno Setup" : f.kind === "nsis" ? "NSIS" : t("un.other"));
/** Why it can be uninstalled from here, or why not. */
const reasonText = (f: Unlisted) => {
  if (f.blocked) return t(`un.why.${f.blocked}`, f.related);
  return t(f.kind === "nsis" ? "un.ok.nsis" : f.shared ? "un.ok.shared" : "un.ok.inno");
};

const matching = computed(() => {
  const q = filter.value.trim().toLowerCase();
  return unlisted.items.filter((f) => !q || [f.app.name, f.app.publisher, f.uninstaller].some((s) => s.toLowerCase().includes(q)));
});
const groups = computed(() =>
  [
    { key: "ready", title: t("un.ready"), items: matching.value.filter((f) => !f.blocked) },
    { key: "only", title: t("un.only"), items: matching.value.filter((f) => f.blocked) },
  ].filter((g) => g.items.length),
);
const rows = computed(() => groups.value.flatMap((g) => g.items));
const current = computed(() => rows.value.find((f) => f.app.id === selectedId.value) ?? null);

async function choose() {
  const folder = await open({ directory: true, defaultPath: unlisted.root || undefined });
  if (typeof folder !== "string") return;
  if (folder !== unlisted.root) unlisted.exclude = [];
  await searchUnlisted(folder);
}

async function exclude() {
  const folder = await open({ directory: true, multiple: true, defaultPath: unlisted.root });
  if (folder) unlisted.exclude = [...new Set([...unlisted.exclude, ...folder])];
}

function uninstall(f: Unlisted) {
  if (!f.blocked && !unlisted.searching) job.value = { mode: "uninstall", apps: [f.app], itemized: true, unlisted: f };
}

const show = (path: string) => api.openFolder(path).catch(report);

function openContext(f: Unlisted, e: MouseEvent) {
  selectedId.value = f.app.id;
  showMenu(e, [
    { label: t("wiz.uninstall"), disabled: !!f.blocked || unlisted.searching, run: () => uninstall(f) },
    { sep: true },
    { label: t("st.openLocation"), run: () => show(f.folder) },
    { label: t("or.copyPath"), run: () => navigator.clipboard.writeText(f.uninstaller).catch(report) },
  ]);
}

function onKey(e: KeyboardEvent) {
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  const list = rows.value;
  if (!list.length) return;
  e.preventDefault();
  const at = list.findIndex((f) => f.app.id === selectedId.value);
  selectedId.value = list[at < 0 ? 0 : Math.max(0, Math.min(list.length - 1, at + (e.key === "ArrowDown" ? 1 : -1)))].app.id;
  const listEl = e.currentTarget as HTMLElement;
  nextTick(() => listEl.querySelector(".orphan-row.active")?.scrollIntoView({ block: "nearest" }));
}
</script>

<template>
  <div class="body">
    <section class="list orphan-list" tabindex="0" @keydown="onKey">
      <div v-if="!unlisted.root" class="find-start">
        <h2>{{ t("un.title") }}</h2>
        <p>{{ t("un.intro") }}</p>
        <button type="button" class="btn primary" @click="choose().catch(report)">{{ t("un.choose") }}</button>
        <p class="note">{{ t("un.introNote") }}</p>
      </div>
      <template v-else>
        <div class="find-bar">
          <div class="find-place">
            <span class="orphan-path" :title="unlisted.root">{{ unlisted.root }}</span>
            <button type="button" class="btn" :disabled="unlisted.searching" @click="choose().catch(report)">{{ t("un.choose") }}</button>
            <button type="button" class="btn" :disabled="unlisted.searching" @click="exclude().catch(report)">{{ t("un.exclude") }}</button>
            <button v-if="unlisted.searching" type="button" class="btn" @click="api.unlistedStop().catch(report)">{{ t("un.stop") }}</button>
            <button v-else type="button" class="btn primary" @click="searchUnlisted(unlisted.root).catch(report)">{{ t("un.again") }}</button>
          </div>
          <div v-if="unlisted.exclude.length" class="find-excluded">
            <span class="note">{{ t("un.excluded") }}</span>
            <button
              v-for="folder in unlisted.exclude"
              :key="folder"
              type="button"
              class="chip"
              :disabled="unlisted.searching"
              :title="t('un.include')"
              :aria-label="`${t('un.include')}: ${folder}`"
              @click="unlisted.exclude = unlisted.exclude.filter((x) => x !== folder)"
            >
              {{ folder }} ×
            </button>
          </div>
        </div>

        <div v-if="unlisted.searching" class="empty orphan-empty">
          <p role="status">{{ t("un.searching", unlisted.folders, unlisted.found) }}</p>
          <div class="progress" role="progressbar"><i></i></div>
        </div>
        <template v-else>
          <p v-if="unlisted.stopped" class="notice find-notice">{{ t("un.stopped") }}</p>
          <p v-if="!unlisted.items.length && !unlisted.stopped && !unlisted.error" class="empty">{{ t("un.none") }}</p>
          <p v-else-if="!rows.length && filter" class="empty">{{ t("list.noMatch", filter, t("nav.unlisted")) }}</p>
          <div v-for="g in groups" :key="g.key" class="orphan-group">
            <div class="check orphan-group-head">
              <span class="orphan-group-title">{{ g.title }}</span>
              <span class="count">{{ g.items.length }}</span>
            </div>
            <div
              v-for="f in g.items"
              :key="f.app.id"
              class="orphan-row find-row"
              :class="{ active: f.app.id === selectedId }"
              @click="selectedId = f.app.id"
              @contextmenu.prevent.stop="openContext(f, $event)"
            >
              <img class="app-icon" :src="appIcon(f.app)" alt="" />
              <div class="orphan-main">
                <div class="orphan-title">
                  <span class="orphan-name" :title="f.app.name">{{ f.app.name }}</span>
                  <span class="chip">{{ kindText(f) }}</span>
                </div>
                <div class="orphan-path" :title="f.uninstaller">{{ f.uninstaller }}</div>
                <div class="orphan-meta">
                  <span v-if="f.blocked" class="chip warn">{{ t(`un.tag.${f.blocked}`, f.related) }}</span>
                  <span v-if="f.modified" class="orphan-date">{{ f.modified }}</span>
                  <span class="trace-size">{{ formatSize(f.app.size_kb) }}</span>
                </div>
              </div>
              <button v-if="!f.blocked" type="button" class="btn" @click.stop="uninstall(f)">{{ t("wiz.uninstall") }}</button>
            </div>
          </div>
        </template>
      </template>
    </section>

    <aside class="panel" :class="{ closed: !prefs.details }" :inert="!prefs.details" aria-live="polite">
      <div class="panel-inner">
        <template v-if="current">
          <div class="panel-head">
            <img class="app-icon" :src="appIcon(current.app)" alt="" />
            <h2>{{ current.app.name }}</h2>
          </div>
          <div class="panel-actions">
            <button v-if="!current.blocked" type="button" class="btn danger" @click="uninstall(current)">{{ t("wiz.uninstall") }}</button>
            <button type="button" class="btn" @click="show(current.folder)">{{ t("st.openLocation") }}</button>
          </div>
          <p :class="current.blocked ? 'notice' : 'note'">{{ reasonText(current) }}</p>
          <dl class="props">
            <dt>{{ t("un.kind") }}</dt>
            <dd>{{ kindText(current) }}</dd>
            <template v-if="current.app.version">
              <dt>{{ t("col.version") }}</dt>
              <dd>{{ current.app.version }}</dd>
            </template>
            <template v-if="current.app.publisher">
              <dt>{{ t("col.publisher") }}</dt>
              <dd>{{ current.app.publisher }}</dd>
            </template>
            <template v-if="current.app.size_kb">
              <dt>{{ t("or.size") }}</dt>
              <dd>{{ formatSize(current.app.size_kb) }}</dd>
            </template>
            <template v-if="current.modified">
              <dt>{{ t("or.modified") }}</dt>
              <dd>{{ current.modified }}</dd>
            </template>
          </dl>
          <div>
            <p class="note">{{ t("un.folder") }}</p>
            <p class="command">{{ current.folder }}</p>
          </div>
          <div>
            <p class="note">{{ t("un.file") }}</p>
            <p class="command">{{ current.uninstaller }}</p>
          </div>
        </template>
        <p v-else class="empty">{{ t("panel.none") }}</p>
      </div>
    </aside>
  </div>
</template>

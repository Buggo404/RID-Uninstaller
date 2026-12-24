<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { report } from "./actions";
import { type SourceName, type SourceReport, type UpdateItem, SOURCES, api, canSave } from "./api";
import { useColumns } from "./columns";
import { type MsgKey, t } from "./i18n";
import PackageIcon from "./PackageIcon.vue";
import { prefs } from "./prefs";
import { byText, filter, refreshUpdates, savePackages, silentSources, spotlight, upgradeJob, upgradePackages, upgrades } from "./store";
import TableHead from "./TableHead.vue";
import PickBar from "./PickBar.vue";
import PickIcon from "./PickIcon.vue";
import { menu, prefsPage, showMenu } from "./ui";
import UpgradeTasks from "./UpgradeTasks.vue";
import { useVirtual } from "./virtual";

const cols = useColumns("updates", () => [
  { key: "name", label: t("col.name"), width: 0, sortable: true },
  { key: "source", label: t("col.source"), width: 110, sortable: true },
  { key: "installed", label: t("upd.installed"), width: 120 },
  { key: "available", label: t("upd.available"), width: 120 },
]);
const span = computed(() => cols.columns.length + (cols.filler ? 1 : 0));

/* What is shown: one source or all of them, narrowed by the search box. */
const source = ref<SourceName | "">("");
const sort = ref({ key: "name", desc: false });
const perSource = computed(() => {
  const counts = new Map<SourceName, number>();
  for (const u of upgrades.items) counts.set(u.source, (counts.get(u.source) ?? 0) + 1);
  return [...counts].sort((a, b) => b[1] - a[1]);
});
watch(perSource, (now) => source.value && !now.some(([s]) => s === source.value) && !upgrades.loading && (source.value = ""));
const rows = computed(() => {
  const q = filter.value.trim().toLowerCase();
  const list = upgrades.items.filter((u) => (!source.value || u.source === source.value) && (!q || u.name.toLowerCase().includes(q) || u.id.toLowerCase().includes(q)));
  // The store keeps them by name already.
  if (sort.value.key === "source") list.sort((a, b) => byText(SOURCES[a.source], SOURCES[b.source]));
  return sort.value.desc ? list.reverse() : list;
});
function sortBy(key: string) {
  sort.value = { key, desc: sort.value.key === key && !sort.value.desc };
}

const listEl = ref<HTMLElement>();
const rowH = computed(() => (prefs.compact ? 32 : 44));
watch([source, filter], () => listEl.value?.scrollTo(0, 0));

const chosen = ref(new Set<string>());
const selected = computed(() => rows.value.filter((u) => chosen.value.has(u.id)));
const savable = computed(() => selected.value.filter(canSave));
/** While updates run nothing can be started, and the room is needed for them. */
const barShown = computed(() => selected.value.length > 0 && !upgradeJob.running);
const all = computed(() => rows.value.length > 0 && selected.value.length === rows.value.length);

function toggle(u: UpdateItem) {
  if (chosen.value.has(u.id)) chosen.value.delete(u.id);
  else chosen.value.add(u.id);
}

/** All that are shown, or none of them; what another source has ticked stays as it is. */
function toggleAll() {
  const next = new Set(chosen.value);
  const on = !all.value;
  for (const u of rows.value) {
    if (on) next.add(u.id);
    else next.delete(u.id);
  }
  chosen.value = next;
}

const view = useVirtual(listEl, () => rows.value.length, () => rowH.value, 33, () => (barShown.value ? 64 : 0));
const visible = computed(() => rows.value.slice(view.first, view.last));

/** The row the keyboard is on. */
const active = ref<string | null>(null);
function onKey(e: KeyboardEvent) {
  const list = rows.value;
  if (!list.length || e.target !== listEl.value) return;
  const at = list.findIndex((u) => u.id === active.value);
  const page = Math.max(1, Math.floor((listEl.value.clientHeight - 33) / rowH.value) - 1);
  const to = { ArrowDown: at + 1, ArrowUp: at < 0 ? 0 : at - 1, PageDown: at + page, PageUp: at - page, Home: 0, End: list.length - 1 }[e.key];
  if (to !== undefined) {
    const next = Math.max(0, Math.min(to, list.length - 1));
    active.value = list[next].id;
    view.reveal(next);
  } else if (e.key === " " && at >= 0) toggle(list[at]);
  else if (e.key.toLowerCase() === "a" && e.ctrlKey) toggleAll();
  else if (e.key === "Escape" && selected.value.length && !filter.value && !menu.value) chosen.value = new Set();
  else return;
  e.preventDefault();
  e.stopPropagation();
}

/** The row the global search located. Only marked: ticking would choose it for installing. */
const spotted = ref<string | null>(null);
watch(
  spotlight,
  async (spot) => {
    if (spot?.kind !== "update") return;
    spotlight.value = null;
    source.value = "";
    await nextTick();
    view.reveal(rows.value.findIndex((u) => u.id === spot.id), true);
    active.value = spotted.value = spot.id;
    listEl.value?.focus({ preventScroll: true });
    setTimeout(() => spotted.value === spot.id && (spotted.value = null), 2400);
  },
  { immediate: true },
);

const run = (items: UpdateItem[]) => upgradePackages(items).catch(report);

/* What a run has taken over is no longer chosen, however it ends: the run itself offers to try again. */
watch(
  () => upgradeJob.tasks,
  (tasks) => {
    for (const x of tasks) chosen.value.delete(x.id);
    // The mark of the keyboard's row would look like a choice that is left over.
    if (tasks.some((x) => x.id === active.value)) active.value = null;
  },
);
/* Nor is what a check no longer finds, or it would be chosen again when it comes back. */
watch(
  () => upgrades.loading,
  (loading) => {
    if (loading) return;
    const ids = new Set(upgrades.items.map((u) => u.id));
    chosen.value = new Set([...chosen.value].filter((id) => ids.has(id)));
  },
);

function openContext(u: UpdateItem, e: MouseEvent) {
  showMenu(e, [
    { label: t("upd.one"), disabled: upgradeJob.running, run: () => run([u]) },
    { label: t("upd.selected", selected.value.length), disabled: !selected.value.length || upgradeJob.running, run: () => run(selected.value) },
    { label: t("dl.saveOne"), disabled: !canSave(u) || upgradeJob.running, run: () => savePackages([u]).catch(report) },
    { sep: true },
    { label: t("upd.all", rows.value.length), disabled: !rows.value.length || upgradeJob.running, run: () => run(rows.value) },
  ]);
}

const recheck = () => refreshUpdates().catch(report);

/* What each source said. One that is simply not on this computer is not worth a line, except WinGet. */
const answered = computed(() => upgrades.sources.filter((s) => s.state === "answered"));
const names = (list: { source: SourceName }[]) => list.map((s) => SOURCES[s.source]).join(", ");
/** WinGet cannot open its own index: the one failure with a known way out. */
const sourceBroken = (s: SourceReport) => s.source === "winget" && /0x8A15(0045|004B|000F|000B|0012)/i.test(s.reason);
function why(s: SourceReport): string {
  if (s.state === "missing") return t("src.wingetMissing");
  if (s.reason === "timed-out") return t("src.timedOut");
  return sourceBroken(s) ? `${t("src.wingetBroken")}\n${s.reason}` : s.reason;
}
const APP_INSTALLER = "https://apps.microsoft.com/detail/9nblggh4nns1";

onMounted(() => {
  if (!upgrades.checked && !upgrades.loading) recheck();
});
</script>

<template>
  <div class="body">
    <div class="upd-main">
      <div v-if="upgrades.items.length" class="upd-bar">
        <div v-if="perSource.length > 1" class="pills" role="group" :aria-label="t('col.source')">
          <button type="button" class="pill" :aria-pressed="!source" @click="source = ''">{{ t("upd.allSources") }}<b>{{ upgrades.items.length }}</b></button>
          <button v-for="[s, n] in perSource" :key="s" type="button" class="pill" :aria-pressed="source === s" @click="source = source === s ? '' : s">{{ SOURCES[s] }}<b>{{ n }}</b></button>
        </div>
        <span v-else class="upd-count">{{ t("upd.total", upgrades.items.length) }}</span>
        <button type="button" class="btn ghost" :disabled="!rows.length" @click="toggleAll">{{ t(all ? "pick.none" : "upd.chooseAll") }}</button>
      </div>

      <div class="list-box">
      <section ref="listEl" class="list" :class="{ picking: barShown }" tabindex="0" :aria-label="t('nav.updates')" @keydown="onKey" @scroll.passive="view.onScroll">
        <table v-if="rows.length" role="grid" aria-multiselectable="true" :aria-rowcount="rows.length" :style="{ '--row-h': `${rowH}px`, minWidth: `${cols.minWidth}px` }">
          <TableHead :cols="cols" :sort="sort" @sort="sortBy" />
          <tbody>
            <tr v-if="view.first" class="spacer" aria-hidden="true" :style="{ height: `${view.first * rowH}px` }"><td :colspan="span"></td></tr>
            <tr
              v-for="(u, i) in visible"
              :key="u.id"
              :aria-rowindex="view.first + i + 1"
              :aria-selected="chosen.has(u.id)"
              :class="{ spot: spotted === u.id, picked: chosen.has(u.id), at: active === u.id }"
              @click="(active = u.id), toggle(u)"
              @dblclick="run([u])"
              @contextmenu.prevent.stop="openContext(u, $event)"
            >
              <td v-for="c in cols.columns" :key="c.key" :class="`col-${c.key}`">
                <div v-if="c.key === 'name'" class="name-cell">
                  <PickIcon :on="chosen.has(u.id)" @pick="(active = u.id), toggle(u)"><PackageIcon :id="u.id" :source="u.source" :name="u.name" /></PickIcon>
                  <span class="text" :title="`${u.name}\n${u.id.slice(u.id.indexOf(':') + 1)}`">{{ u.name }}</span>
                </div>
                <template v-else-if="c.key === 'source'">{{ SOURCES[u.source] }}</template>
                <span v-else-if="c.key === 'installed'" :title="u.installed">{{ u.installed }}</span>
                <span v-else class="available" :title="u.available">{{ u.available }}</span>
              </td>
              <td v-if="cols.filler"></td>
            </tr>
            <tr v-if="view.last < rows.length" class="spacer" aria-hidden="true" :style="{ height: `${(rows.length - view.last) * rowH}px` }"><td :colspan="span"></td></tr>
          </tbody>
        </table>

        <div v-else class="upd-empty" role="status">
          <template v-if="upgrades.items.length">
            <p>{{ t("list.noMatch", filter, source ? SOURCES[source] : t("nav.updates")) }}</p>
            <button type="button" class="btn" @click="(filter = ''), (source = '')">{{ t("list.reset") }}</button>
          </template>
          <template v-else-if="upgrades.loading || !(upgrades.checked || upgrades.error)">
            <div class="progress"><i></i></div>
            <p>{{ t("upd.checking") }}</p>
          </template>
          <template v-else-if="upgrades.error || silentSources.length">
            <strong>{{ t("upd.notSure") }}</strong>
            <p v-if="upgrades.error">{{ upgrades.error }}</p>
            <p v-for="s in silentSources" :key="s.source" class="why"><b v-if="!why(s).startsWith(SOURCES[s.source])">{{ SOURCES[s.source] }}: </b>{{ why(s) }}</p>
            <div class="upd-empty-buttons">
              <button type="button" class="btn primary" @click="recheck">{{ t("upd.recheck") }}</button>
              <button v-if="silentSources.some((s) => s.state === 'missing')" type="button" class="btn" @click="api.openUrl(APP_INSTALLER).catch(report)">{{ t("src.getWinget") }}</button>
            </div>
          </template>
          <template v-else>
            <strong>{{ t("upd.noneFound") }}</strong>
            <p v-if="answered.length">{{ t("upd.noneIn", names(answered)) }}</p>
            <p>{{ t("upd.limits") }}</p>
            <button type="button" class="btn" @click="recheck">{{ t("upd.recheck") }}</button>
          </template>
        </div>
      </section>
        <PickBar :show="barShown" :text="t('upd.chosen', selected.length)" @clear="chosen = new Set()">
          <button v-if="savable.length" type="button" class="pick-more" :title="t('dl.saveInfo')" @click="savePackages(savable).catch(report)">{{ t("dl.save", savable.length) }}</button>
          <button type="button" class="pick-go" @click="run(selected)">{{ t("pick.update", selected.length) }}</button>
        </PickBar>
      </div>
      <UpgradeTasks v-if="upgradeJob.tasks.length" />
    </div>

    <aside class="panel" :class="{ closed: !prefs.details }" :inert="!prefs.details">
      <div class="panel-inner">
        <div class="panel-head">
          <h2>{{ t("nav.updates") }}</h2>
        </div>
        <div class="panel-actions">
          <button type="button" class="btn primary" :disabled="upgradeJob.running || !rows.length" @click="run(rows)">
            {{ t("upd.all", rows.length) }}
          </button>
        </div>
        <section v-if="upgrades.sources.length || upgrades.pending.length" class="sources" aria-live="polite">
          <h3>{{ t("src.title") }}</h3>
          <ul>
            <li v-for="s in silentSources" :key="s.source" class="bad">
              <span class="source-name">{{ SOURCES[s.source] }}</span><span>{{ t(`src.${s.state}` as MsgKey) }}</span>
              <p>{{ why(s) }}</p>
              <button v-if="s.state === 'missing'" type="button" class="link" @click="api.openUrl(APP_INSTALLER).catch(report)">{{ t("src.getWinget") }}</button>
            </li>
            <li v-for="s in answered" :key="s.source">
              <span class="source-name">{{ SOURCES[s.source] }}</span><span>{{ s.updates ? t("upd.total", s.updates) : t("src.none") }}</span>
              <p v-if="s.source === 'winget' && upgrades.wingetDirect">{{ t("proxy.wingetDirect") }}</p>
            </li>
            <li v-if="upgrades.pending.length" class="wait"><span>{{ t("src.asking", names(upgrades.pending.map((source) => ({ source })))) }}</span></li>
          </ul>
          <p class="note">{{ t("upd.limits") }}</p>
        </section>
        <button type="button" class="link upd-settings" @click="prefsPage = 'apps'">{{ t("upd.settings") }}</button>
      </div>
    </aside>
  </div>
</template>

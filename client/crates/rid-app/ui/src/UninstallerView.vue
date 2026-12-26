<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { actionItems, askAbout, canUninstall, jump } from "./actions";
import { type App, type InstallerInfo, SOURCES, api, appIcon, formatSize } from "./api";
import { useColumns } from "./columns";
import { type MsgKey, lang, locales, t } from "./i18n";
import { type SortKey, prefs } from "./prefs";
import PickBar from "./PickBar.vue";
import PickIcon from "./PickIcon.vue";
import { type Row, category, clearPicks, pickedFirst, picking, current, elsewhere, filter, isRecent, loading, rows, selected, selection, setOpen, sizeOf, spotlight, start } from "./store";
import TableHead from "./TableHead.vue";
import { showMenu } from "./ui";

const listEl = ref<HTMLElement>();
const brokenIcons = ref(new Set<string>());
/** Where a range starts, what was picked besides it, and the row the keyboard is on. */
let anchor: string | null = null;
let besides = new Set<string>();
const cursor = ref<string | null>(null);

defineExpose({ focusList: () => listEl.value?.focus() });

const cols = useColumns("uninstaller", () => [
  { key: "name", label: t("col.name"), width: 0, sortable: true },
  { key: "size", label: t("col.size"), width: 92, sortable: true, hidden: !prefs.columns.size },
  { key: "date", label: t("col.date"), width: 140, sortable: true, hidden: !prefs.columns.date },
  { key: "publisher", label: t("col.publisher"), width: 190, sortable: true, hidden: !prefs.columns.publisher },
  { key: "version", label: t("col.version"), width: 130, sortable: true, hidden: !prefs.columns.version },
  { key: "update", label: t("col.update"), width: 110, hidden: !prefs.columns.update },
  { key: "traced", label: t("col.traced"), width: 64, hidden: !prefs.columns.traced },
]);
const span = computed(() => cols.columns.length + (cols.filler ? 1 : 0));

// Only the rows in view (plus a margin) are in the DOM, so a machine with thousands of
// programs scrolls like one with fifty and only asks for the icons it shows.
const HEAD = 33;
const rowH = computed(() => (prefs.compact ? 30 : 40));
const scrollTop = ref(0);
const viewH = ref(800);
const first = computed(() => Math.max(0, Math.floor(scrollTop.value / rowH.value) - 8));
const last = computed(() => Math.min(rows.value.length, Math.ceil((scrollTop.value + viewH.value) / rowH.value) + 8));
const visible = computed(() => rows.value.slice(first.value, last.value));

const resized = new ResizeObserver(([entry]) => (viewH.value = entry.contentRect.height));
onMounted(() => listEl.value && resized.observe(listEl.value));
onUnmounted(() => resized.disconnect());
watch([category, filter], () => listEl.value?.scrollTo(0, 0));

/** The bar with what is picked covers the end of the list. */
const foot = computed(() => (picking.value ? 64 : 0));

function reveal(index: number) {
  const el = listEl.value;
  if (!el) return;
  const top = index * rowH.value;
  if (top < el.scrollTop) el.scrollTop = top;
  else if (top + rowH.value + HEAD + foot.value > el.scrollTop + el.clientHeight) el.scrollTop = top + rowH.value + HEAD + foot.value - el.clientHeight;
}

/** A row the global search located: selected, scrolled to the middle and briefly marked. */
const spotted = ref<string | null>(null);
let spotTimer = 0;
watch(
  spotlight,
  async (spot) => {
    if (spot?.kind !== "app") return;
    spotlight.value = null;
    await nextTick();
    const at = rows.value.findIndex((r) => r.app.id === spot.id);
    const el = listEl.value;
    if (at < 0 || !el) return;
    select(spot.id, false);
    el.scrollTop = Math.max(0, at * rowH.value + HEAD - (el.clientHeight - rowH.value) / 2);
    el.focus({ preventScroll: true });
    spotted.value = spot.id;
    clearTimeout(spotTimer);
    spotTimer = window.setTimeout(() => (spotted.value = null), 1600);
  },
  { immediate: true },
);

function sortBy(key: string) {
  if (key === "traced") return;
  if (prefs.sort.key === key) prefs.sort.desc = !prefs.sort.desc;
  else prefs.sort = { key: key as SortKey, desc: false };
}

function formatDate(day: string | null): string {
  if (!day) return "";
  return new Date(`${day}T00:00:00`).toLocaleDateString(locales[lang.value], {
    year: "numeric",
    month: "short",
    day: "2-digit",
  });
}

/** Splits a name around the search hit so the hit can be emphasised. */
function nameParts(name: string): [string, string, string] {
  const q = filter.value.trim();
  const at = q ? name.toLowerCase().indexOf(q.toLowerCase()) : -1;
  return at < 0 ? [name, "", ""] : [name.slice(0, at), name.slice(at, at + q.length), name.slice(at + q.length)];
}

/** Looks at one program, or, with `keep`, adds it to those picked or takes it out again. */
function select(id: string, keep: boolean) {
  if (!keep) selected.clear();
  if (keep && selected.has(id)) selected.delete(id);
  else selected.add(id);
  pickedFirst.value = keep && selected.size > 0;
  anchor = cursor.value = id;
  besides = new Set(keep ? selected : []);
}

/** Everything from the start of the range to here, and what had been picked before. */
function selectTo(id: string) {
  const ids = rows.value.map((r) => r.app.id);
  if (!anchor || !ids.includes(anchor)) return select(id, picking.value);
  const [from, to] = [ids.indexOf(anchor), ids.indexOf(id)].sort((a, b) => a - b);
  selected.clear();
  for (const i of [...besides, ...ids.slice(from, to + 1)]) selected.add(i);
  cursor.value = id;
}

function onRow(id: string, e: MouseEvent) {
  if (e.shiftKey) selectTo(id);
  else select(id, e.ctrlKey || picking.value);
}

function onPick(id: string, e: MouseEvent) {
  if (e.shiftKey) selectTo(id);
  // A program that was only being looked at does not count as picked, unless it is this one.
  else if (picking.value) select(id, true);
  else {
    selected.clear();
    select(id, true);
  }
}

function openContext(row: Row, e: MouseEvent) {
  if (!selected.has(row.app.id)) select(row.app.id, picking.value);
  showMenu(e, actionItems.value);
}

function onListKey(e: KeyboardEvent) {
  const list = rows.value;
  if (!list.length) return;
  const lastId = cursor.value ?? selection.value.at(-1)?.id;
  const at = list.findIndex((r) => r.app.id === lastId);
  const row = list[at];
  let to = at;
  if (e.key === "ArrowDown") to = Math.min(at + 1, list.length - 1);
  else if (e.key === "ArrowUp") to = Math.max(at - 1, 0);
  else if (e.key === "Home") to = 0;
  else if (e.key === "End") to = list.length - 1;
  else if (e.key === "ArrowRight" && row) return setOpen(row, true);
  else if (e.key === "ArrowLeft" && row) return setOpen(row, false);
  else if (e.key === " " && row) {
    e.preventDefault();
    if (picking.value || !selected.has(row.app.id)) return select(row.app.id, true);
    // Already looked at: the first one picked.
    pickedFirst.value = true;
    besides = new Set(selected);
    return;
  } else if (e.key.toLowerCase() === "a" && e.ctrlKey) {
    e.preventDefault();
    for (const r of list) selected.add(r.app.id);
    pickedFirst.value = true;
    return;
  } else return;
  e.preventDefault();
  const id = list[to].app.id;
  if (e.shiftKey) selectTo(id);
  else if (picking.value) cursor.value = id;
  else select(id, false);
  reveal(to);
}

const categoryName = computed(() => {
  const key = `cat.${category.value}` as MsgKey;
  return category.value === "recent" ? t(key, "").replace(/\s*[(（].*$/, "") : t(key);
});

const totalSize = computed(() => selection.value.reduce((sum, a) => sum + (sizeOf(a) ?? 0), 0));
const hasIcon = (a: App) => !brokenIcons.value.has(a.id);

/** Which installer built the selected program; read on demand, since it means opening its uninstaller. */
const installer = ref<InstallerInfo | null>(null);
watch(
  () => current.value?.id,
  (id) => {
    installer.value = null;
    if (!id) return;
    api
      .installerOf(id)
      .then((found) => {
        if (current.value?.id === id) installer.value = found;
      })
      .catch(() => {});
  },
  { immediate: true },
);
</script>

<template>
  <div class="body">
    <div class="list-box">
    <section ref="listEl" class="list" :class="{ picking }" tabindex="0" @keydown="onListKey" @scroll.passive="scrollTop = ($event.target as HTMLElement).scrollTop">
      <table role="grid" aria-multiselectable="true" :aria-rowcount="rows.length" :style="{ '--row-h': `${rowH}px`, minWidth: `${cols.minWidth}px` }">
        <TableHead :cols="cols" :sort="prefs.sort" @sort="sortBy" />
        <tbody>
          <tr v-if="first" class="spacer" aria-hidden="true" :style="{ height: `${first * rowH}px` }"><td :colspan="span"></td></tr>
          <tr
            v-for="row in visible"
            :key="row.app.id"
            :aria-selected="selected.has(row.app.id)"
            :class="{ recent: prefs.highlightRecent && category !== 'recent' && isRecent(row.app), spot: spotted === row.app.id, picked: picking && selected.has(row.app.id), at: picking && cursor === row.app.id }"
            @click="onRow(row.app.id, $event)"
            @dblclick="picking || start('uninstall')"
            @contextmenu.prevent.stop="openContext(row, $event)"
          >
            <td v-for="c in cols.columns" :key="c.key" :class="`col-${c.key}`">
              <div v-if="c.key === 'name'" class="name-cell" :style="{ paddingLeft: `${row.depth * 24}px` }">
                <button
                  v-if="row.kids && prefs.updates !== 'always'"
                  type="button"
                  class="twisty"
                  :class="{ open: row.open }"
                  :aria-expanded="row.open"
                  :aria-label="row.app.name"
                  @click.stop="setOpen(row, !row.open)"
                >
                  ›
                </button>
                <PickIcon :on="picking && selected.has(row.app.id)" :hint="t('pick.hint')" @pick="onPick(row.app.id, $event)">
                  <img v-if="hasIcon(row.app)" class="app-icon" :src="appIcon(row.app)" alt="" @error="brokenIcons.add(row.app.id)" />
                  <span v-else class="app-icon placeholder" aria-hidden="true"></span>
                </PickIcon>
                <span class="text" :title="row.app.name">
                  {{ nameParts(row.app.name)[0] }}<mark>{{ nameParts(row.app.name)[1] }}</mark
                  >{{ nameParts(row.app.name)[2] }}
                  <span v-if="prefs.mark32 && row.app.is_32bit" class="bits">{{ t("list.bit32") }}</span>
                  <span v-if="row.app.update" class="bits" :title="t('upd.availableOf', row.app.update)">↑</span>
                  <span v-if="row.app.broken" class="bits">{{ t("list.broken") }}</span>
                </span>
              </div>
              <template v-else-if="c.key === 'size'">{{ formatSize(sizeOf(row.app)) }}</template>
              <template v-else-if="c.key === 'date'">{{ formatDate(row.app.install_date) }}</template>
              <template v-else-if="c.key === 'publisher'">{{ row.app.publisher }}</template>
              <template v-else-if="c.key === 'version'">{{ row.app.version }}</template>
              <template v-else-if="c.key === 'update'">
                <span v-if="row.app.update" class="available">{{ row.app.update }}</span>
              </template>
              <span v-else-if="c.key === 'traced' && row.app.traced" class="traced-mark" role="img" :aria-label="t('col.traced')"></span>
            </td>
            <td v-if="cols.filler"></td>
          </tr>
          <tr v-if="last < rows.length" class="spacer" aria-hidden="true" :style="{ height: `${(rows.length - last) * rowH}px` }">
            <td :colspan="span"></td>
          </tr>
        </tbody>
      </table>
      <p v-if="loading && !rows.length" class="empty">{{ t("list.loading") }}</p>
      <p v-else-if="!rows.length && filter" class="empty">
        {{ t("list.noMatch", filter, categoryName) }}<br />
        <button type="button" class="btn ghost" @click="filter = ''">{{ t("list.reset") }}</button>
      </p>
      <p v-else-if="!rows.length" class="empty">{{ t("list.empty", categoryName) }}</p>
      <div v-if="elsewhere.size" class="elsewhere" role="status">
        <span>{{ t("list.elsewhere") }}</span>
        <button v-for="[c, n] in elsewhere" :key="c" type="button" class="btn" @click="category = c">{{ t(`cat.${c}`) }} · {{ n }}</button>
      </div>
    </section>
      <PickBar :show="picking" :text="[t('pick.programs', selection.length), formatSize(totalSize)].filter(Boolean).join(' · ')" @clear="clearPicks">
        <button v-if="selection.every(canUninstall)" type="button" class="pick-go" @click="start('uninstall')">{{ t("pick.uninstall", selection.length) }}</button>
        <button v-else type="button" class="pick-go" @click="start('force')">{{ t("act.forceBatch") }}</button>
      </PickBar>
    </div>

    <aside class="panel" :class="{ closed: !prefs.details }" :inert="!prefs.details" aria-live="polite">
     <div class="panel-inner">
      <template v-if="current">
        <div class="panel-head">
          <img v-if="hasIcon(current)" class="app-icon" :src="appIcon(current)" alt="" />
          <span v-else class="app-icon placeholder" aria-hidden="true"></span>
          <h2>{{ current.name }}</h2>
        </div>
        <p v-if="current.broken" class="note">{{ t("panel.broken") }}</p>
        <p v-else-if="current.id.startsWith('TRACE:')" class="note">{{ t("panel.tracedOnly") }}</p>
        <p v-else-if="!canUninstall(current)" class="note">{{ t("panel.noUninstall") }}</p>
        <div class="panel-actions">
          <button v-if="current.broken" type="button" class="btn danger" @click="start('entry')">{{ t("act.removeEntry") }}</button>
          <button v-else-if="canUninstall(current)" type="button" class="btn danger" @click="start('uninstall')">{{ t("panel.uninstall") }}</button>
          <button v-if="current.modify_path" type="button" class="btn" @click="start('modify')">{{ t("panel.modify") }}</button>
          <button type="button" class="btn" @click="start('force')">{{ t("act.force") }}</button>
          <button type="button" class="btn" @click="askAbout(current)">{{ t("act.askAi") }}</button>
        </div>
        <dl class="props">
          <template v-if="SOURCES[current.source]">
            <dt>{{ t("col.source") }}</dt>
            <dd>{{ SOURCES[current.source] }}</dd>
          </template>
          <template v-if="current.version">
            <dt>{{ t("col.version") }}</dt>
            <dd>{{ current.version }}</dd>
          </template>
          <template v-if="current.publisher">
            <dt>{{ t("col.publisher") }}</dt>
            <dd>{{ current.publisher }}</dd>
          </template>
          <template v-if="current.install_date">
            <dt>{{ t("col.date") }}</dt>
            <dd>{{ formatDate(current.install_date) }}</dd>
          </template>
          <template v-if="sizeOf(current)">
            <dt>{{ t("col.size") }}</dt>
            <dd>{{ formatSize(sizeOf(current)) }}</dd>
          </template>
          <template v-if="installer && installer.kind !== 'unknown'">
            <dt>{{ t("panel.installer") }}</dt>
            <dd>{{ t(`inst.${installer.kind}` as MsgKey) }}</dd>
          </template>
        </dl>
        <button v-if="current.install_location" type="button" class="link" @click="jump.folder()">{{ current.install_location }}</button>
        <button v-if="current.url" type="button" class="link" @click="jump.website()">{{ current.url }}</button>
        <button v-if="current.reg_path" type="button" class="link" @click="jump.registry()">{{ t("panel.registry") }}</button>
      </template>
      <template v-else-if="selection.length > 1">
        <div class="panel-head">
          <h2>{{ t("panel.selected", selection.length) }}</h2>
        </div>
        <div class="panel-actions">
          <button type="button" class="btn" @click="start('force')">{{ t("act.forceBatch") }}</button>
          <button v-if="selection.every((a) => a.reg_path !== '')" type="button" class="btn" @click="start('entry')">
            {{ t("act.removeEntryBatch") }}
          </button>
        </div>
      </template>
      <p v-else class="empty">{{ t("panel.none") }}</p>
     </div>
    </aside>
  </div>
</template>

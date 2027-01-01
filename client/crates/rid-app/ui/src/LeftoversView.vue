<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { report } from "./actions";
import { type Orphan, type OrphanCategory, type Report, api, formatSize, localMessage, targetText } from "./api";
import { type MsgKey, t } from "./i18n";
import { prefs } from "./prefs";
import { selectAll } from "./review";
import { filter, leftovers, orphanCategories, orphanChecked, refresh, refreshOrphans, spotlight } from "./store";
import { confirmBox, showMenu, showHistory, showToast } from "./ui";

const selectedKey = ref<string | null>(null);
const listEl = ref<HTMLElement>();
const spotted = ref<string | null>(null);
// Locating a leftover selects its row; its tick, which decides what is removed, is left alone.
watch(
  spotlight,
  async (spot) => {
    if (spot?.kind !== "leftover") return;
    spotlight.value = null;
    selectedKey.value = spot.id;
    await nextTick();
    listEl.value?.querySelector<HTMLElement>(".orphan-row.active")?.scrollIntoView({ block: "center" });
    listEl.value?.focus({ preventScroll: true });
    spotted.value = spot.id;
    setTimeout(() => spotted.value === spot.id && (spotted.value = null), 1600);
  },
  { immediate: true },
);
const removing = ref(false);
const resultReport = ref<Report | null>(null);
const resultDialog = ref<HTMLDialogElement>();

const textOf = (o: Orphan) => targetText(o.target);
const reasonText = (o: Orphan) => t(`or.${o.reason}` as MsgKey);
const categoryText = (c: OrphanCategory) => t(`oc.${c}` as MsgKey);
const scoreLabel = (o: Orphan) => t(o.score >= 85 ? "or.high" : o.score >= 60 ? "or.medium" : "or.low");

const matches = (o: Orphan, q: string) =>
  !q ||
  o.label.toLowerCase().includes(q) ||
  textOf(o).toLowerCase().includes(q) ||
  (o.related ?? "").toLowerCase().includes(q) ||
  reasonText(o).toLowerCase().includes(q) ||
  categoryText(o.category).toLowerCase().includes(q);

const groups = computed(() => {
  const q = filter.value.trim().toLowerCase();
  return orphanCategories
    .filter((category) => leftovers.group === "all" || leftovers.group === category)
    .map((category) => {
      const items = leftovers.items.filter((o) => o.category === category && matches(o, q));
      return { category, items, all: items.length > 0 && items.every((o) => orphanChecked.has(o.id)), some: items.some((o) => orphanChecked.has(o.id)) };
    })
    .filter((g) => g.items.length > 0);
});

const rows = computed(() => groups.value.flatMap((g) => g.items));
const groupName = computed(() => (leftovers.group === "all" ? t("nav.leftovers") : t(`oc.${leftovers.group}` as MsgKey)));
const current = computed(() => rows.value.find((o) => o.id === selectedKey.value) ?? null);
// Only rows the current search/group shows are removed, so a hidden tick can never be deleted by accident.
const checkedItems = computed(() => rows.value.filter((o) => orphanChecked.has(o.id)));
const checkedKb = computed(() => checkedItems.value.reduce((sum, o) => sum + o.size_kb, 0));
const failures = computed(() => resultReport.value?.log.filter((l) => !l.ok) ?? []);
const okCount = computed(() => (resultReport.value ? resultReport.value.log.length - failures.value.length : 0));

const cutoff = () => new Date(Date.now() - 30 * 864e5).toISOString().slice(0, 10);
const isRecent = (o: Orphan) => !!o.last_modified && o.last_modified >= cutoff();

function toggle(o: Orphan) {
  if (orphanChecked.has(o.id)) orphanChecked.delete(o.id);
  else orphanChecked.add(o.id);
}

/** The row ticked last; Shift-clicking another one gives everything between them the same tick. */
let anchor: string | null = null;
function tick(o: Orphan, e: MouseEvent) {
  const list = rows.value;
  const from = e.shiftKey ? list.findIndex((x) => x.id === anchor) : -1;
  const to = list.indexOf(o);
  const span = from < 0 ? [o] : list.slice(Math.min(from, to), Math.max(from, to) + 1);
  toggleGroup({ items: span }, (e.target as HTMLInputElement).checked);
  anchor = o.id;
}

/** Items listed in the same category and lying side by side, such as those of one Steam library. */
function neighbours(o: Orphan) {
  const parent = (x: Orphan) => textOf(x).slice(0, textOf(x).lastIndexOf("\\")).toLowerCase();
  return rows.value.filter((x) => x.category === o.category && parent(x) === parent(o));
}

function toggleGroup(g: { items: Orphan[] }, checked: boolean) {
  for (const item of g.items) {
    if (checked) orphanChecked.add(item.id);
    else orphanChecked.delete(item.id);
  }
}

const allTicked = computed(() => rows.value.length > 0 && checkedItems.value.length === rows.value.length);
const canTickAll = computed(() => rows.value.length > 0 && !leftovers.scanning && !removing.value);

/** The box in the header: everything the category and the search show, folders only after a question. */
async function toggleAll() {
  const { clear, tick, ask } = selectAll(rows.value, orphanChecked);
  if (clear) return toggleGroup({ items: rows.value }, false);
  toggleGroup({ items: tick }, true);
  if (ask.length && (await confirmBox(t("or.confirmFolders", ask.length)))) toggleGroup({ items: ask }, true);
}

defineExpose({ toggleAll, canTickAll, allTicked, someTicked: computed(() => checkedItems.value.length > 0) });

function registryPath(key: string) {
  if (key.startsWith("HKLM\\")) return "HKEY_LOCAL_MACHINE" + key.slice(4);
  if (key.startsWith("HKCU\\")) return "HKEY_CURRENT_USER" + key.slice(4);
  return key;
}

function locationOf(o: Orphan): string {
  const target = o.target;
  if (target.kind === "dir") return target.path;
  if (target.kind === "file") return target.path.replace(/\\[^\\]*$/, "");
  if (target.kind === "reg_key" || target.kind === "reg_value") return registryPath(target.key);
  return "";
}

function openLocation(o: Orphan) {
  const target = o.target;
  if (target.kind === "dir") return api.openFolder(target.path).catch(report);
  if (target.kind === "file") return api.openFolder(locationOf(o)).catch(report);
  if (target.kind === "reg_key" || target.kind === "reg_value") return api.openRegistry(registryPath(target.key)).catch(report);
}

function openContext(o: Orphan, e: MouseEvent) {
  selectedKey.value = o.id;
  showMenu(e, [
    { label: t("or.selectFolder"), disabled: o.category === "folder" || neighbours(o).length < 2, run: () => toggleGroup({ items: neighbours(o) }, true) },
    { label: t("or.copyPath"), run: () => navigator.clipboard.writeText(textOf(o)).catch(report) },
    { label: t("st.openLocation"), disabled: !locationOf(o), run: () => openLocation(o) },
  ]);
}

async function rescan() {
  await refreshOrphans().catch(report);
  if (selectedKey.value && !leftovers.items.some((o) => o.id === selectedKey.value)) selectedKey.value = null;
}

async function removeSelected() {
  const items = checkedItems.value;
  if (!items.length || removing.value) return;
  const kb = formatSize(checkedKb.value) || "0 KB";
  const question = prefs.permanentDelete
    ? t("or.confirmRemovePermanent", items.length, kb)
    : t("or.confirmRemove", items.length, kb);
  const documents = items.filter((o) => o.documents).length;
  if (!(await confirmBox(documents ? `${question}\n\n${t("or.confirmDocuments", documents)}` : question))) return;
  removing.value = true;
  try {
    const done = await api.removeOrphans(items.map((o) => o.target), prefs.permanentDelete);
    // What could not be removed stays ticked for another try.
    const kept = new Set(done.log.filter((l) => !l.ok).map((l) => `${l.target.kind} ${targetText(l.target)}`));
    for (const o of items) if (!kept.has(`${o.target.kind} ${textOf(o)}`)) orphanChecked.delete(o.id);
    if (kept.size || done.pending_reboot.length) {
      resultReport.value = done;
      resultDialog.value?.showModal();
    } else {
      const open = done.batch ? [{ label: t("wiz.openQuarantine"), run: () => void (showHistory.value = true) }] : [];
      showToast(t("or.resultTitle"), t(done.batch ? "wiz.doneUndo" : "wiz.done", done.log.length), open);
    }
    // The installed list may have lost a broken entry; the leftover scan is stale either way.
    await Promise.all([refresh().catch(console.error), refreshOrphans().catch(console.error)]);
    if (selectedKey.value && !leftovers.items.some((o) => o.id === selectedKey.value)) selectedKey.value = null;
  } catch (e) {
    report(e);
  } finally {
    removing.value = false;
  }
}

function onKey(e: KeyboardEvent) {
  const list = rows.value;
  if (!list.length) return;
  const at = list.findIndex((o) => o.id === selectedKey.value);
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    const to = at < 0 ? 0 : Math.max(0, Math.min(list.length - 1, at + (e.key === "ArrowDown" ? 1 : -1)));
    selectedKey.value = list[to].id;
    nextTick(() => listEl.value?.querySelector(".orphan-row.active")?.scrollIntoView({ block: "nearest" }));
  } else if (e.key === " " && at >= 0 && !(e.target instanceof HTMLInputElement)) {
    e.preventDefault();
    toggle(list[at]);
  }
}

onMounted(() => {
  // Opening the section runs the scan once; later visits keep the result until refresh or rescan.
  if (!leftovers.scanned && !leftovers.scanning) refreshOrphans().catch(report);
});
</script>

<template>
  <div class="body">
    <section ref="listEl" class="list orphan-list" tabindex="0" @keydown="onKey">
      <div v-if="leftovers.scanning && !leftovers.items.length" class="empty orphan-empty">
        <p>{{ t("or.scanning") }}</p>
        <div class="progress" role="progressbar"><i></i></div>
      </div>
      <template v-else>
        <p v-if="!groups.length && filter" class="empty">{{ t("list.noMatch", filter, groupName) }}</p>
        <p v-else-if="!groups.length && leftovers.items.length" class="empty">{{ t("or.emptyGroup") }}</p>
        <p v-else-if="!groups.length" class="empty">{{ t("or.none") }}</p>
        <template v-else>
          <div v-for="g in groups" :key="g.category" class="orphan-group">
            <label class="check orphan-group-head">
              <!-- Folders are guesses that can hold a program's data: no one click takes them all (#47). The box in the header asks first. -->
              <input
                v-if="g.category !== 'folder'"
                type="checkbox"
                :checked="g.all"
                :indeterminate="g.some && !g.all"
                @change="toggleGroup(g, ($event.target as HTMLInputElement).checked)"
              />
              <span class="orphan-group-title">{{ categoryText(g.category) }}</span>
              <span class="count">{{ g.items.length }}</span>
            </label>
            <div
              v-for="o in g.items"
              :key="o.id"
              class="orphan-row"
              :class="{ active: o.id === selectedKey, ticked: orphanChecked.has(o.id), spot: spotted === o.id }"
              @click="selectedKey = o.id"
              @contextmenu.prevent.stop="openContext(o, $event)"
            >
              <label class="orphan-check" @click.stop>
                <input type="checkbox" :checked="orphanChecked.has(o.id)" :aria-label="`${o.label}: ${textOf(o)}`" @click="tick(o, $event)" />
              </label>
              <div class="orphan-main">
                <div class="orphan-title">
                  <span class="orphan-name" :title="o.label">{{ o.label }}</span>
                  <span v-if="o.documents" class="chip warn">{{ t("wiz.documents", o.documents) }}</span>
                </div>
                <div class="orphan-path" :title="textOf(o)">{{ textOf(o) }}</div>
                <div class="orphan-meta">
                  <span class="chip" :class="{ warn: !o.certain }">{{ reasonText(o) }}</span>
                  <span v-if="o.last_modified" class="orphan-date">{{ o.last_modified }}</span>
                  <span class="trace-size">{{ formatSize(o.size_kb) }}</span>
                </div>
              </div>
            </div>
          </div>
        </template>
      </template>
    </section>

    <aside class="panel" :class="{ closed: !prefs.details }" :inert="!prefs.details" aria-live="polite">
      <div class="panel-inner">
        <div class="orphan-actions">
          <button type="button" class="btn" :disabled="leftovers.scanning || removing" @click="rescan">
            {{ leftovers.scanning ? t("or.scanning") : t("or.rescan") }}
          </button>
          <button type="button" class="btn danger" :disabled="!checkedItems.length || removing || leftovers.scanning" @click="removeSelected">
            {{ `${t("or.remove")} (${checkedItems.length})` }}
          </button>
        </div>
        <p v-if="leftovers.scanned" class="note">{{ t("or.scanned", leftovers.scannedRoots, leftovers.durationMs) }}</p>
        <p v-if="leftovers.warnings.length" class="notice" :title="leftovers.warnings.join('\n')">
          {{ t("status.warnings", leftovers.warnings.length) }}
        </p>

        <hr v-if="rows.length" class="orphan-divider" />
        <template v-if="current">
          <div class="panel-head">
            <h2>{{ current.label }}</h2>
          </div>
          <dl class="props">
            <dt>{{ t("or.category") }}</dt>
            <dd>{{ categoryText(current.category) }}</dd>
            <dt>{{ t("or.evidence") }}</dt>
            <dd>{{ reasonText(current) }}</dd>
            <dt>{{ t("or.confidence") }}</dt>
            <dd>{{ scoreLabel(current) }}</dd>
            <template v-if="current.related">
              <dt>{{ t("or.related") }}</dt>
              <dd class="command">{{ current.related }}</dd>
            </template>
            <template v-if="current.last_modified">
              <dt>{{ t("or.modified") }}</dt>
              <dd>{{ current.last_modified }}</dd>
            </template>
            <template v-if="current.size_kb">
              <dt>{{ t("or.size") }}</dt>
              <dd>{{ formatSize(current.size_kb) }}</dd>
            </template>
          </dl>
          <p v-if="current.documents" class="notice">{{ t("wiz.documents", current.documents) }}</p>
          <p v-if="current.category === 'dev_cache'" class="note">{{ t("or.cacheNote") }}</p>
          <p v-else-if="!current.certain" class="note">{{ t("or.reviewNote") }}</p>
          <p v-else class="note">{{ t("or.strongNote") }}</p>
          <p v-if="current.contains_executable" class="note">{{ t("or.containsExecutable") }}</p>
          <p v-if="isRecent(current)" class="note">{{ t("or.recentWarning") }}</p>
          <button v-if="locationOf(current)" type="button" class="link" @click="openLocation(current)">{{ textOf(current) }}</button>
          <p v-else class="command">{{ textOf(current) }}</p>
        </template>
        <p v-else-if="rows.length" class="empty">{{ t("or.previewHint") }}</p>
      </div>
    </aside>

    <dialog ref="resultDialog" class="dialog wizard" aria-labelledby="leftovers-result-title" @close="resultReport = null">
      <h2 id="leftovers-result-title">{{ t("or.resultTitle") }}</h2>
      <template v-if="resultReport">
        <p role="status">{{ t("wiz.done", okCount) }}</p>
        <div v-if="failures.length" class="notice" role="alert">
          <p>{{ t("wiz.doneFailed", failures.length) }}</p>
          <ul>
            <li v-for="(f, i) in failures" :key="i">{{ targetText(f.target) }}: {{ localMessage(f.message) }}</li>
          </ul>
        </div>
        <div v-if="resultReport.pending_reboot.length" class="notice">
          <p>{{ t(resultReport.batch ? "wiz.pending" : "wiz.pendingDelete") }}</p>
          <ul>
            <li v-for="p in resultReport.pending_reboot" :key="p">{{ p }}</li>
          </ul>
        </div>
        <p v-if="resultReport.batch" class="note">{{ t("wiz.undo") }}</p>
      </template>
      <form method="dialog" class="dialog-buttons">
        <span class="spacer"></span>
        <button class="btn primary" autofocus>{{ t("btn.close") }}</button>
      </form>
    </dialog>
  </div>
</template>

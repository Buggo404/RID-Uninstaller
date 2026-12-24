<script setup lang="ts">
import { computed, nextTick, ref, shallowRef } from "vue";
import { report } from "./actions";
import { type App, type Orphan, type StartupItem, SOURCES, type UpdateItem, appIcon, iconUrl, targetText } from "./api";
import { type MsgKey, t } from "./i18n";
import { type Pinyin, cachedPinyin, highlight, rank } from "./search";
import {
  type SpotKind,
  iconOf,
  inv,
  isRecent,
  leftovers,
  loading,
  locate,
  refreshOrphans,
  refreshStartup,
  refreshUpdates,
  silentSources,
  startup,
  startupKey,
  upgrades,
} from "./store";
import { notify } from "./ui";

const emit = defineEmits<{ page: [query: string] }>();
const dialog = ref<HTMLDialogElement>();
const input = ref<HTMLInputElement>();
const query = ref("");
const active = ref(0);
const more = ref(new Set<SpotKind>());
let returnFocus: HTMLElement | null = null;

/* Pinyin is a dictionary of its own; it is loaded the first time the search opens, and Chinese names match
   by pinyin from then on. Until it is there, they still match as text. */
const pinyin = shallowRef<Pinyin>();
async function loadPinyin() {
  if (pinyin.value) return;
  try {
    const { pinyin: convert } = await import("pinyin-pro");
    pinyin.value = cachedPinyin(convert as unknown as (text: string, options: object) => string[]);
  } catch (e) {
    console.error(e);
  }
}

interface Hit {
  kind: SpotKind;
  id: string;
  title: string;
  sub: string;
  icon?: string;
  badges: string[];
}

const PER_GROUP = 6;
const kindLabel: Record<SpotKind, MsgKey> = { app: "gs.programs", startup: "tb.startup", update: "nav.updates", leftover: "nav.leftovers" };

function appHit(a: App): Hit {
  const badges = [t(`cat.${a.category}`)];
  if (isRecent(a)) badges.push(t("gs.recent"));
  if (a.update) badges.push(t("gs.hasUpdate", a.update));
  const sub = [a.publisher, a.version, SOURCES[a.source]].filter(Boolean).join(" · ");
  return { kind: "app", id: a.id, title: a.name, sub, icon: appIcon(a), badges };
}
const startupHit = (i: StartupItem): Hit => ({
  kind: "startup",
  id: startupKey(i),
  title: i.title,
  sub: [t(`st.${i.source}` as MsgKey), i.company].filter(Boolean).join(" · "),
  icon: i.exe ? iconUrl(i.exe) : undefined,
  badges: [t(`st.${i.status}` as MsgKey)],
});
const updateHit = (u: UpdateItem): Hit => ({
  kind: "update",
  icon: iconOf(u.id) || undefined,
  id: u.id,
  title: u.name,
  sub: `${SOURCES[u.source] ?? u.source} · ${u.installed} → ${u.available}`,
  badges: [],
});
const leftoverHit = (o: Orphan): Hit => ({
  kind: "leftover",
  id: o.id,
  title: o.label,
  sub: targetText(o.target),
  badges: [t(`oc.${o.category}` as MsgKey)],
});

const groups = computed(() => {
  const q = query.value.trim();
  const py = pinyin.value;
  // Counted up to 500, shown up to 50: past that, refining the query beats scrolling.
  const take = (kind: SpotKind, found: { item: Hit }[]) => ({
    kind,
    total: found.length,
    hits: found.slice(0, more.value.has(kind) ? 50 : PER_GROUP).map((f) => f.item),
  });
  if (!q) return [];
  return [
    take(
      "app",
      rank(q, inv.value.apps, (a) => ({ name: a.name, extra: [a.publisher, a.install_location, a.id, SOURCES[a.source], a.version], pinyinExtra: [a.publisher] }), py, 500).map(
        (r) => ({ item: appHit(r.item) }),
      ),
    ),
    take(
      "startup",
      rank(q, startup.items, (i) => ({ name: i.title, extra: [i.company, i.command, i.exe, i.name, t(`st.${i.source}` as MsgKey)], pinyinExtra: [i.company] }), py, 500).map((r) => ({
        item: startupHit(r.item),
      })),
    ),
    take(
      "update",
      rank(q, upgrades.items, (u) => ({ name: u.name, extra: [u.id, SOURCES[u.source] ?? u.source, u.installed, u.available] }), py, 500).map((r) => ({ item: updateHit(r.item) })),
    ),
    take(
      "leftover",
      rank(q, leftovers.items, (o) => ({ name: o.label, extra: [targetText(o.target), o.related ?? "", t(`oc.${o.category}` as MsgKey)], pinyinExtra: [o.related ?? ""] }), py, 500).map(
        (r) => ({ item: leftoverHit(r.item) }),
      ),
    ),
  ];
});
const flat = computed(() => groups.value.flatMap((g) => g.hits));
const anyHit = computed(() => flat.value.length > 0);

/** What a group says about its data: still coming, never read, or broken; empty when its results are complete. */
function stateOf(kind: SpotKind): { text: string; action?: { label: string; run: () => unknown } } | null {
  if (kind === "app") return loading.value ? { text: t("gs.reading") } : null;
  if (kind === "startup") {
    if (startup.loading) return { text: t("gs.reading") };
    if (startup.error) return { text: t("gs.failed", startup.error), action: { label: t("prefs.retry"), run: () => refreshStartup().catch(report) } };
    return null;
  }
  if (kind === "update") {
    if (upgrades.loading) return { text: t("upd.checking") };
    if (upgrades.error) return { text: t("gs.failed", upgrades.error), action: { label: t("prefs.retry"), run: () => refreshUpdates().catch(report) } };
    if (!upgrades.checked) return { text: t("gs.updatesNotChecked"), action: { label: t("gs.checkNow"), run: () => refreshUpdates().catch(report) } };
    return silentSources.value.length ? { text: t("status.warnings", silentSources.value.length) } : null;
  }
  if (leftovers.scanning) return { text: t("or.scanning") };
  if (leftovers.error) return { text: t("gs.failed", leftovers.error), action: { label: t("prefs.retry"), run: () => refreshOrphans().catch(report) } };
  if (!leftovers.scanned) return { text: t("gs.leftoversNotScanned"), action: { label: t("gs.scanNow"), run: () => refreshOrphans().catch(report) } };
  return null;
}

/** Opens the search. The startup list is read from this computer and cheap, so it is read if missing;
 * updates and leftovers mean asking package managers or scanning disks, which only happens on request. */
function open() {
  if (dialog.value?.open) return input.value?.focus();
  returnFocus = document.activeElement as HTMLElement | null;
  query.value = "";
  active.value = 0;
  more.value = new Set();
  dialog.value?.showModal();
  input.value?.focus();
  void loadPinyin();
  if (!startup.loaded && !startup.loading) refreshStartup().catch(() => {});
}

function close(restoreFocus = true) {
  dialog.value?.close();
  if (restoreFocus && returnFocus?.isConnected) returnFocus.focus();
}

async function choose(hit: Hit) {
  close(false);
  if (!locate(hit.kind, hit.id)) {
    returnFocus?.focus();
    notify(t("gs.gone", hit.title));
  }
}

function toPage() {
  const q = query.value;
  close(false);
  emit("page", q);
}

function move(by: number) {
  const n = flat.value.length;
  if (!n) return;
  active.value = (active.value + by + n) % n;
  nextTick(() => dialog.value?.querySelector(".gs-hit.active")?.scrollIntoView({ block: "nearest" }));
}

function onKey(e: KeyboardEvent) {
  // Keys that pick a candidate in an input method belong to it.
  if (e.isComposing || e.keyCode === 229) return;
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    move(e.key === "ArrowDown" ? 1 : -1);
  } else if (e.key === "Enter") {
    // Stopped here: the window's own Enter would otherwise uninstall what was just located.
    e.preventDefault();
    e.stopPropagation();
    const hit = flat.value[active.value];
    if (hit) void choose(hit);
  } else if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    close();
  }
}

const indexOf = (hit: Hit) => flat.value.indexOf(hit);
const parts = (text: string) => highlight(text, query.value);
function toggleMore(kind: SpotKind) {
  const next = new Set(more.value);
  if (next.has(kind)) next.delete(kind);
  else next.add(kind);
  more.value = next;
}

defineExpose({ open });
</script>

<template>
  <dialog ref="dialog" class="dialog global-search" :aria-label="t('gs.title')" @keydown="onKey" @cancel.prevent="close()" @click.self="close()">
    <div class="gs-bar">
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M7 12A5 5 0 1 0 7 2a5 5 0 0 0 0 10zM14 14l-3.5-3.5" /></svg>
      <input
        ref="input"
        v-model="query"
        class="gs-input"
        type="text"
        autocomplete="off"
        spellcheck="false"
        role="combobox"
        aria-expanded="true"
        aria-controls="gs-results"
        :aria-activedescendant="flat[active] ? `gs-${active}` : undefined"
        :placeholder="t('gs.placeholder')"
        @input="active = 0"
      />
      <button type="button" class="btn ghost gs-scope" :title="t('gs.pageOnlyTip')" @click="toPage">{{ t("gs.pageOnly") }}</button>
      <kbd class="gs-key">Esc</kbd>
    </div>

    <div id="gs-results" class="gs-results" role="listbox" :aria-label="t('gs.title')">
      <p v-if="!query.trim()" class="gs-empty">{{ t("gs.hint") }}</p>
      <template v-else>
        <section v-for="g in groups.filter((g) => g.total || stateOf(g.kind))" :key="g.kind" class="gs-group" :aria-label="t(kindLabel[g.kind])">
          <header class="gs-group-head">
            <span>{{ t(kindLabel[g.kind]) }}</span>
            <span v-if="g.total" class="count">{{ g.total }}</span>
            <span class="spacer"></span>
            <template v-if="stateOf(g.kind)">
              <span class="gs-state">{{ stateOf(g.kind)!.text }}</span>
              <button v-if="stateOf(g.kind)!.action" type="button" class="btn ghost gs-small" @click="stateOf(g.kind)!.action!.run()">
                {{ stateOf(g.kind)!.action!.label }}
              </button>
            </template>
          </header>
          <div
            v-for="hit in g.hits"
            :id="`gs-${indexOf(hit)}`"
            :key="hit.kind + hit.id"
            class="gs-hit"
            role="option"
            :aria-selected="indexOf(hit) === active"
            :class="{ active: indexOf(hit) === active }"
            @mousemove="active = indexOf(hit)"
            @click="choose(hit)"
          >
            <img v-if="hit.icon" class="app-icon" :src="hit.icon" alt="" @error="($event.target as HTMLImageElement).style.visibility = 'hidden'" />
            <span v-else class="app-icon placeholder" aria-hidden="true"></span>
            <span class="gs-text">
              <span class="gs-title">{{ parts(hit.title)[0] }}<mark>{{ parts(hit.title)[1] }}</mark>{{ parts(hit.title)[2] }}</span>
              <span v-if="hit.sub" class="gs-sub">{{ hit.sub }}</span>
            </span>
            <span v-for="b in hit.badges" :key="b" class="chip">{{ b }}</span>
          </div>
          <button v-if="g.total > PER_GROUP" type="button" class="btn ghost gs-more" @click="toggleMore(g.kind)">
            {{ more.has(g.kind) ? t("gs.fewer") : t("gs.more", Math.min(g.total, 50)) }}
          </button>
        </section>
        <p v-if="!anyHit" class="gs-empty">{{ t("gs.none", query.trim()) }}</p>
      </template>
    </div>
    <footer class="gs-foot">
      <span><kbd>↑</kbd><kbd>↓</kbd> {{ t("gs.keysMove") }}</span>
      <span><kbd>Enter</kbd> {{ t("gs.keysOpen") }}</span>
      <span><kbd>Esc</kbd> {{ t("gs.keysClose") }}</span>
    </footer>
  </dialog>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from "vue";
import { open } from "@tauri-apps/plugin-dialog";
import AiPrefs from "./AiPrefs.vue";
import { api, formatSize, type InstalledFont, localMessage } from "./api";
import { lang, locales, type MsgKey, t } from "./i18n";
import PrefRow from "./PrefRow.vue";
import ProxyPrefs from "./ProxyPrefs.vue";
import { prefs, saveError, savePrefs } from "./prefs";
import { fontSizes, zoomLevels } from "./prefsSchema";
import RSelect from "./RSelect.vue";
import Segmented from "./Segmented.vue";
import { confirmBox, prefsPage } from "./ui";

const emit = defineEmits<{ close: [] }>();
const dialog = ref<HTMLDialogElement>();
/** Focus goes back where it was when the dialog closes, so the list keeps its place for the keyboard. */
const returnFocus = document.activeElement as HTMLElement | null;

const sections = [
  { id: "general", key: "prefs.general", icon: "M4 7h10 M18 7h2 M4 12h4 M12 12h8 M4 17h12 M16 5v4 M10 10v4 M18 15v4" },
  { id: "list", key: "prefs.listSearch", icon: "M4 6h16 M4 12h10 M4 18h7 M16.5 18.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5z M18.5 20.5l2 2" },
  { id: "uninstall", key: "prefs.uninstallQuarantine", icon: "M4 8h16v11H4z M3 4h18v4H3z M10 12h4" },
  { id: "apps", key: "prefs.softwareUpdates", icon: "M20 12a8 8 0 1 1-2.3-5.7 M20 4v5h-5" },
  { id: "ai", key: "prefs.aiService", icon: "M12 3l1.8 4.7L18.5 9.5l-4.7 1.8L12 16l-1.8-4.7L5.5 9.5l4.7-1.8z M18 15l.9 2.1 2.1.9-2.1.9L18 21l-.9-2.1-2.1-.9 2.1-.9z" },
] as const;
type Section = (typeof sections)[number]["id"];
const section = ref<Section>(prefsPage.value ?? "general");
const sectionOptions = computed(() => sections.map((s) => ({ value: s.id, label: t(s.key as MsgKey) })));
const sectionTitle = computed(() => t(sections.find((s) => s.id === section.value)!.key as MsgKey));

/** Labels written for the old form end in a colon; in a row they read better without. */
const bare = (key: MsgKey) => t(key).replace(/\s*[:：]\s*$/, "");

const languages = computed(() => [
  { value: "auto" as const, label: t("view.langAuto") },
  { value: "zh" as const, label: "简体中文" },
  { value: "en" as const, label: "English" },
  { value: "es" as const, label: "Español" },
  { value: "fr" as const, label: "Français" },
  { value: "ja" as const, label: "日本語" },
  { value: "pt" as const, label: "Português (Brasil)" },
  { value: "ru" as const, label: "Русский" },
]);
const themes = computed(() => [
  { value: "auto" as const, label: t("prefs.schemeAuto") },
  { value: "light" as const, label: t("prefs.schemeLight") },
  { value: "dark" as const, label: t("prefs.schemeDark") },
  { value: "catppuccin-frappe" as const, label: t("prefs.schemeCatppuccinFrappe") },
]);
const zoomOptions = zoomLevels.map((value) => ({ value, label: `${value}%` }));
const fonts = ref<InstalledFont[]>([]);
const fontsLoading = ref(true);
const fontsFailed = ref(false);
const fontOptions = computed(() => {
  const locale = locales[lang.value];
  const compare = new Intl.Collator(locale).compare;
  const options = fonts.value.map(({ name, names }) => {
    const local = names[locale.toLowerCase()];
    return { value: name, label: local && local !== name ? `${local} (${name})` : name, searchText: Object.values(names).join(" ") };
  }).sort((a, b) => compare(a.label, b.label));
  if (prefs.fontFamily !== "default" && !options.some((font) => font.value === prefs.fontFamily)) {
    options.unshift({ value: prefs.fontFamily, label: prefs.fontFamily, searchText: "" });
  }
  return [{ value: "default", label: t("prefs.fontDefault"), searchText: "" }, ...options];
});

async function readFonts() {
  try {
    fonts.value = await api.installedFonts();
  } catch {
    fontsFailed.value = true;
  } finally {
    fontsLoading.value = false;
  }
}

const fontSizeOptions = fontSizes.map((value) => ({ value, label: `${value} px` }));
const startPages = computed(() => [
  ...(["all", "apps", "system", "hidden", "store"] as const).map((value) => ({ value, label: t(`cat.${value}`) })),
  { value: "recent" as const, label: t("cat.recent", "").replace(/\s*[(（].*$/, "") },
  { value: "updates" as const, label: t("nav.updates") },
  { value: "startup" as const, label: t("tb.startup") },
  { value: "leftovers" as const, label: t("nav.leftovers") },
]);
const updateTree = computed(() => [
  { value: "collapsed" as const, label: t("prefs.updatesCollapsed") },
  { value: "expanded" as const, label: t("prefs.updatesExpanded") },
  { value: "always" as const, label: t("prefs.updatesAlways") },
]);
const wizard = computed(() => [
  { value: "ask" as const, label: t("prefs.wizardAsk") },
  { value: "auto" as const, label: t("prefs.wizardAuto") },
  { value: "off" as const, label: t("prefs.wizardOff") },
]);
const review = computed(() => [
  { value: "certain" as const, label: t("prefs.reviewCertain") },
  { value: "all" as const, label: t("prefs.reviewAll") },
  { value: "auto" as const, label: t("prefs.reviewAuto") },
]);
/** Removing without a look is agreed to once, when it is chosen. */
async function setReview(mode: typeof prefs.review) {
  if (mode === "auto" && prefs.review !== "auto" && !(await confirmBox(t("prefs.reviewWarn")))) return;
  prefs.review = mode;
}
const retention = computed(() => (["7", "30", "90", "never"] as const).map((value) => ({ value, label: t(`prefs.q${value}`) })));

/* Explorer's context menu: what the switch shows is what the registry says, read again after each change. */
const contextMenu = reactive({ on: false, busy: true, error: "" });
async function readContextMenu() {
  contextMenu.on = await api.contextMenuEnabled().catch(() => contextMenu.on);
  contextMenu.busy = false;
}
async function toggleContextMenu() {
  if (contextMenu.busy) return;
  const want = !contextMenu.on;
  contextMenu.busy = true;
  contextMenu.error = "";
  try {
    await api.setContextMenu(want, t("shell.trace"), t("shell.uninstall"));
  } catch (e) {
    contextMenu.error = t("prefs.contextMenuFailed", String(e));
  }
  await readContextMenu();
}

/* Downloads: the folder is checked before it is taken over; deleting concerns only what RID put there. */
const downloads = reactive({ folder: "", files: 0, size: 0, busy: false, error: "", done: "" });
async function readDownloads() {
  const found = await api.downloadsOverview(prefs.downloadFolder);
  Object.assign(downloads, { folder: found.folder, files: found.files, size: found.size_kb });
}
async function withDownloads(work: () => Promise<void>) {
  Object.assign(downloads, { busy: true, error: "", done: "" });
  try {
    await work();
    await readDownloads();
  } catch (e) {
    downloads.error = localMessage(String(e));
  } finally {
    downloads.busy = false;
  }
}
const setDownloadFolder = (folder: string) =>
  withDownloads(async () => {
    await api.downloadsCheck(folder);
    prefs.downloadFolder = folder;
  });
async function pickDownloadFolder() {
  const folder = await open({ directory: true });
  if (typeof folder === "string") await setDownloadFolder(folder);
}
async function cleanDownloads() {
  if (!(await confirmBox(t("dl.cleanAsk", downloads.files, formatSize(downloads.size))))) return;
  await withDownloads(async () => {
    const result = await api.downloadsClean(null);
    downloads.done = t("dl.cleaned", result.files);
    if (result.kept.length) downloads.error = t("dl.kept", result.kept.map(([path, why]) => `${path} (${t(`dl.why.${why}`)})`).join("\n"));
  });
}

/** Stays mounted while other pages are looked at, so that nothing typed there is lost. */
const aiPrefs = ref<InstanceType<typeof AiPrefs>>();
const proxyPrefs = ref<InstanceType<typeof ProxyPrefs>>();
/** Mounted when first looked at: it asks WinGet about its settings. */
const appsSeen = ref(false);
watch(section, (s) => s === "apps" && (appsSeen.value = true), { immediate: true });
/** The form of this page that has to be applied. */
const editor = computed(() => (section.value === "ai" ? aiPrefs.value : section.value === "apps" ? proxyPrefs.value : undefined));

const lanes = (["2", "3", "4", "5", "6"] as const).map((value) => ({ value, label: value }));
const laneCount = computed({ get: () => String(prefs.parallelCount) as (typeof lanes)[number]["value"], set: (n) => (prefs.parallelCount = Number(n)) });

/** Closing with changes not applied asks first; everything else is already saved. */
async function requestClose() {
  if ((aiPrefs.value?.dirty || proxyPrefs.value?.dirty) && !(await confirmBox(t("prefs.unsaved")))) return;
  dialog.value?.close();
}

function onCancel(e: Event) {
  e.preventDefault();
  void requestClose();
}

onMounted(() => {
  dialog.value?.showModal();
  void readFonts();
  void readContextMenu();
  void withDownloads(async () => {});
});
onUnmounted(() => returnFocus?.isConnected && returnFocus.focus());
</script>

<template>
  <dialog ref="dialog" class="dialog prefs" aria-labelledby="prefs-title" @cancel="onCancel" @close="emit('close')">
    <aside class="prefs-nav">
      <h2 id="prefs-title">{{ t("prefs.title") }}</h2>
      <nav role="tablist" aria-orientation="vertical" :aria-label="t('prefs.section')">
        <button
          v-for="s in sections"
          :key="s.id"
          type="button"
          class="nav"
          role="tab"
          :class="{ active: section === s.id }"
          :aria-selected="section === s.id"
          @click="section = s.id"
        >
          <svg viewBox="0 0 24 24" aria-hidden="true"><path :d="s.icon" /></svg>
          <span class="nav-text">{{ t(s.key as MsgKey) }}</span>
        </button>
      </nav>
    </aside>

    <div class="prefs-main">
      <header class="prefs-head">
        <RSelect v-model="section" class="prefs-picker" :options="sectionOptions" :label="t('prefs.section')" />
        <h3 class="prefs-page-title">{{ sectionTitle }}</h3>
      </header>

      <div class="prefs-scroll" role="tabpanel" :aria-label="sectionTitle">
        <template v-if="section === 'general'">
          <section class="pref-group">
            <h4>{{ t("prefs.groupAppearance") }}</h4>
            <PrefRow :label="bare('prefs.language')"><RSelect v-model="prefs.lang" :options="languages" :label="bare('prefs.language')" /></PrefRow>
            <PrefRow :label="bare('prefs.scheme')"><RSelect v-model="prefs.theme" :options="themes" :label="bare('prefs.scheme')" /></PrefRow>
            <PrefRow :label="t('prefs.fontFamily')">
              <RSelect
                v-model="prefs.fontFamily"
                :options="fontOptions"
                :disabled="fontsLoading"
                :label="t('prefs.fontFamily')"
                :search-label="t('prefs.fontSearch')"
                :empty-label="t('prefs.fontNone')"
              />
            </PrefRow>
            <p v-if="fontsFailed" class="pref-error" role="status">{{ t("prefs.fontLoadFailed") }}</p>
            <PrefRow :label="t('prefs.fontSize')"><RSelect v-model="prefs.fontSize" :options="fontSizeOptions" :label="t('prefs.fontSize')" /></PrefRow>
            <PrefRow :label="t('prefs.zoom')"><RSelect v-model="prefs.zoom" :options="zoomOptions" :label="t('prefs.zoom')" /></PrefRow>
            <PrefRow :label="t('prefs.startPage')"><RSelect v-model="prefs.startPage" :options="startPages" :label="t('prefs.startPage')" /></PrefRow>
            <PrefRow :label="t('prefs.compact')" for="pref-compact"><input id="pref-compact" v-model="prefs.compact" class="switch" type="checkbox" role="switch" /></PrefRow>
          </section>
          <section class="pref-group">
            <h4>{{ t("prefs.groupExplorer") }}</h4>
            <PrefRow :label="t('prefs.contextMenu')" :desc="t('prefs.contextMenuDesc')" for="pref-context">
              <input
                id="pref-context"
                class="switch"
                type="checkbox"
                role="switch"
                :checked="contextMenu.on"
                :disabled="contextMenu.busy"
                :aria-busy="contextMenu.busy"
                @change="($event.target as HTMLInputElement).checked = contextMenu.on; toggleContextMenu()"
              />
            </PrefRow>
            <p v-if="contextMenu.error" class="pref-error" role="alert">{{ contextMenu.error }}</p>
          </section>
          <section class="pref-group">
            <h4>{{ t("prefs.groupRid") }}</h4>
            <PrefRow :label="t('prefs.offline')" :desc="t('prefs.offlineDesc')" for="pref-offline">
              <input id="pref-offline" v-model="prefs.offline" class="switch" type="checkbox" role="switch" />
            </PrefRow>
            <PrefRow :label="t('prefs.checkRid')" for="pref-rid">
              <input id="pref-rid" v-model="prefs.checkUpdates" class="switch" type="checkbox" role="switch" :disabled="prefs.offline" />
            </PrefRow>
            <PrefRow :label="t('prefs.autoUpdate')" for="pref-auto">
              <input id="pref-auto" v-model="prefs.autoUpdate" class="switch" type="checkbox" role="switch" :disabled="prefs.offline || !prefs.checkUpdates" />
            </PrefRow>
          </section>
        </template>

        <template v-else-if="section === 'list'">
          <section class="pref-group">
            <h4>{{ t("prefs.groupList") }}</h4>
            <PrefRow :label="t('prefs.mark32')" for="pref-32"><input id="pref-32" v-model="prefs.mark32" class="switch" type="checkbox" role="switch" /></PrefRow>
            <PrefRow :label="t('prefs.highlightRecent')" for="pref-recent"><input id="pref-recent" v-model="prefs.highlightRecent" class="switch" type="checkbox" role="switch" /></PrefRow>
            <PrefRow :label="t('prefs.recentInToolbar')" for="pref-recent-nav"><input id="pref-recent-nav" v-model="prefs.recentInToolbar" class="switch" type="checkbox" role="switch" /></PrefRow>
            <PrefRow :label="t('prefs.showUpdates')" for="pref-upd"><input id="pref-upd" v-model="prefs.showUpdates" class="switch" type="checkbox" role="switch" /></PrefRow>
            <PrefRow :label="bare('prefs.updates')">
              <RSelect v-model="prefs.updates" :options="updateTree" :disabled="!prefs.showUpdates" :label="bare('prefs.updates')" />
            </PrefRow>
          </section>
          <section class="pref-group">
            <h4>{{ t("prefs.groupSearch") }}</h4>
            <PrefRow :label="t('prefs.globalSearch')" :desc="t('prefs.globalSearchDesc')" for="pref-global">
              <input id="pref-global" v-model="prefs.globalSearch" class="switch" type="checkbox" role="switch" />
            </PrefRow>
          </section>
        </template>

        <template v-else-if="section === 'uninstall'">
          <section class="pref-group">
            <h4>{{ t("prefs.groupUninstall") }}</h4>
            <PrefRow :label="t('prefs.confirmUninstall')" for="pref-confirm"><input id="pref-confirm" v-model="prefs.confirmUninstall" class="switch" type="checkbox" role="switch" /></PrefRow>
            <PrefRow :label="t('prefs.quietUninstall')" for="pref-quiet"><input id="pref-quiet" v-model="prefs.quietUninstall" class="switch" type="checkbox" role="switch" /></PrefRow>
            <PrefRow :label="bare('prefs.wizard')"><RSelect v-model="prefs.wizard" :options="wizard" :label="bare('prefs.wizard')" /></PrefRow>
            <PrefRow :label="t('prefs.review')" :desc="t(prefs.review === 'auto' && prefs.permanentDelete ? 'prefs.reviewPermanent' : 'prefs.reviewDesc')">
              <RSelect :model-value="prefs.review" :options="review" :label="t('prefs.review')" @update:model-value="setReview" />
            </PrefRow>
          </section>
          <section class="pref-group danger">
            <h4>{{ t("prefs.groupDelete") }}</h4>
            <PrefRow :label="t('prefs.permanentDelete')" :desc="t('prefs.permanentDeleteDesc')" danger for="pref-perm">
              <input id="pref-perm" v-model="prefs.permanentDelete" class="switch" type="checkbox" role="switch" />
            </PrefRow>
            <PrefRow :label="bare('prefs.quarantine')" :desc="t('prefs.quarantineDesc')">
              <RSelect v-model="prefs.quarantine" :options="retention" :disabled="prefs.permanentDelete" :label="bare('prefs.quarantine')" />
            </PrefRow>
          </section>
        </template>

        <div v-if="appsSeen" v-show="section === 'apps'" class="pref-page">
          <section class="pref-group">
            <h4>{{ t("prefs.groupUpdating") }}</h4>
            <PrefRow :label="t('prefs.checkAtStart')" :desc="t('prefs.checkAppUpdatesDesc')" for="pref-apps">
              <input id="pref-apps" v-model="prefs.checkAppUpdates" class="switch" type="checkbox" role="switch" />
            </PrefRow>
            <PrefRow :label="t('prefs.parallel')" :desc="t('prefs.parallelDesc')" for="pref-parallel">
              <input id="pref-parallel" v-model="prefs.parallelUpdates" class="switch" type="checkbox" role="switch" />
            </PrefRow>
            <PrefRow v-if="prefs.parallelUpdates" :label="t('prefs.parallelCount')"><Segmented v-model="laneCount" class="narrow" :options="lanes" :label="t('prefs.parallelCount')" /></PrefRow>
          </section>
          <ProxyPrefs ref="proxyPrefs" />
          <section class="pref-group">
            <h4>{{ t("dl.group") }}</h4>
            <PrefRow :label="t('dl.folder')" :desc="t('dl.folderDesc')" wide>
              <p class="pref-path" :title="downloads.folder">{{ downloads.folder }}</p>
              <div class="pref-buttons">
                <button type="button" class="btn" :disabled="downloads.busy" @click="pickDownloadFolder">{{ t("dl.choose") }}</button>
                <button v-if="prefs.downloadFolder" type="button" class="btn" :disabled="downloads.busy" @click="setDownloadFolder('')">{{ t("dl.default") }}</button>
              </div>
            </PrefRow>
            <PrefRow :label="t('dl.keep')" :desc="t('dl.keepDesc')"><RSelect v-model="prefs.downloadKeep" :options="retention" :label="t('dl.keep')" /></PrefRow>
            <PrefRow :label="downloads.files ? t('dl.now', downloads.files, formatSize(downloads.size)) : t('dl.none')" :desc="t('dl.nowDesc')">
              <button type="button" class="btn" :disabled="downloads.busy || !downloads.files" @click="cleanDownloads">{{ t("dl.clean") }}</button>
            </PrefRow>
            <p v-if="downloads.done" class="pref-ok" role="status">{{ downloads.done }}</p>
            <p v-if="downloads.error" class="pref-error" role="alert">{{ downloads.error }}</p>
          </section>
        </div>

        <AiPrefs v-show="section === 'ai'" ref="aiPrefs" />
      </div>

      <footer class="prefs-foot">
        <p v-if="saveError" class="pref-error" role="alert">
          {{ t("prefs.saveFailed", saveError) }}
          <button type="button" class="btn" @click="savePrefs">{{ t("prefs.retry") }}</button>
        </p>
        <template v-if="editor">
          <p v-if="editor.error" class="pref-error" role="alert">{{ editor.error }}</p>
          <span v-else-if="editor.dirty" class="pref-desc">{{ t("ai.unapplied") }}</span>
          <span v-else-if="editor.done" class="trial-line" role="status"><i class="dot ok"></i>{{ t("prefs.saved") }}</span>
        </template>
        <span class="spacer"></span>
        <template v-if="editor?.dirty">
          <button type="button" class="btn" :disabled="editor.busy" @click="editor.revert">{{ t("prefs.revert") }}</button>
          <button type="submit" :form="section === 'ai' ? 'ai-prefs' : 'proxy-prefs'" class="btn primary" :disabled="editor.busy">{{ t("prefs.apply") }}</button>
        </template>
        <button type="button" class="btn" :class="{ primary: !editor?.dirty }" autofocus @click="requestClose">{{ t("btn.close") }}</button>
      </footer>
    </div>
  </dialog>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref } from "vue";
import { open } from "@tauri-apps/plugin-dialog";
import { api, formatSize, localMessage } from "./api";
import { type MsgKey, t } from "./i18n";
import PrefRow from "./PrefRow.vue";
import { prefs, saveError, savePrefs } from "./prefs";
import RSelect from "./RSelect.vue";
import { confirmBox } from "./ui";

const emit = defineEmits<{ close: [] }>();
const dialog = ref<HTMLDialogElement>();
/** Focus goes back where it was when the dialog closes, so the list keeps its place for the keyboard. */
const returnFocus = document.activeElement as HTMLElement | null;

const sections = [
  { id: "general", key: "prefs.general", icon: "M4 7h10 M18 7h2 M4 12h4 M12 12h8 M4 17h12 M16 5v4 M10 10v4 M18 15v4" },
  { id: "list", key: "prefs.listSearch", icon: "M4 6h16 M4 12h10 M4 18h7 M16.5 18.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5z M18.5 20.5l2 2" },
  { id: "uninstall", key: "prefs.uninstallQuarantine", icon: "M4 8h16v11H4z M3 4h18v4H3z M10 12h4" },
  { id: "updates", key: "prefs.updatesDownloads", icon: "M20 12a8 8 0 1 1-2.3-5.7 M20 4v5h-5" },
  { id: "ai", key: "prefs.aiService", icon: "M12 3l1.8 4.7L18.5 9.5l-4.7 1.8L12 16l-1.8-4.7L5.5 9.5l4.7-1.8z M18 15l.9 2.1 2.1.9-2.1.9L18 21l-.9-2.1-2.1-.9 2.1-.9z" },
] as const;
type Section = (typeof sections)[number]["id"];
const section = ref<Section>("general");
const sectionOptions = computed(() => sections.map((s) => ({ value: s.id, label: t(s.key as MsgKey) })));
const sectionTitle = computed(() => t(sections.find((s) => s.id === section.value)!.key as MsgKey));

/** Labels written for the old form end in a colon; in a row they read better without. */
const bare = (key: MsgKey) => t(key).replace(/\s*[:：]\s*$/, "");

const languages = computed(() => [
  { value: "auto" as const, label: t("view.langAuto") },
  { value: "zh" as const, label: "简体中文" },
  { value: "en" as const, label: "English" },
  { value: "es" as const, label: "Español" },
  { value: "pt" as const, label: "Português (Brasil)" },
  { value: "ru" as const, label: "Русский" },
]);
const themes = computed(() => [
  { value: "auto" as const, label: t("prefs.schemeAuto") },
  { value: "light" as const, label: t("prefs.schemeLight") },
  { value: "dark" as const, label: t("prefs.schemeDark") },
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

/* The AI provider is edited as a whole and applied once it checks out; the key goes to Credential Manager. */
const ai = reactive({ enabled: prefs.ai.enabled, baseUrl: prefs.ai.baseUrl, model: prefs.ai.model, key: "" });
const aiState = reactive({ keySaved: false, error: "", busy: false, done: false });
const aiDirty = computed(
  () => ai.enabled !== prefs.ai.enabled || ai.baseUrl.trim() !== prefs.ai.baseUrl || ai.model.trim() !== prefs.ai.model || ai.key.trim() !== "",
);

function aiRevert() {
  Object.assign(ai, { enabled: prefs.ai.enabled, baseUrl: prefs.ai.baseUrl, model: prefs.ai.model, key: "" });
  aiState.error = "";
}

async function aiApply(): Promise<boolean> {
  aiState.error = "";
  aiState.done = false;
  const baseUrl = ai.baseUrl.trim();
  const model = ai.model.trim();
  if (ai.enabled && (await api.aiProblem(baseUrl, model).catch(() => "?"))) {
    aiState.error = t("prefs.aiInvalid");
    return false;
  }
  aiState.busy = true;
  try {
    if (ai.key.trim()) {
      await api.aiKeySet(ai.key);
      aiState.keySaved = true;
      ai.key = "";
    }
    prefs.ai = { enabled: ai.enabled, baseUrl, model };
    await savePrefs();
    if (saveError.value) throw saveError.value;
    Object.assign(ai, { baseUrl, model });
    aiState.done = true;
    return true;
  } catch (e) {
    aiState.error = String(e);
    return false;
  } finally {
    aiState.busy = false;
  }
}

async function aiClearKey() {
  if (!(await confirmBox(t("prefs.aiKeyClearAsk")))) return;
  try {
    await api.aiKeyClear();
    aiState.keySaved = false;
    ai.key = "";
  } catch (e) {
    aiState.error = String(e);
  }
}

/** Closing with AI changes not applied asks first; everything else is already saved. */
async function requestClose() {
  if (aiDirty.value && !(await confirmBox(t("prefs.unsaved")))) return;
  dialog.value?.close();
}

function onCancel(e: Event) {
  e.preventDefault();
  void requestClose();
}

onMounted(() => {
  dialog.value?.showModal();
  void readContextMenu();
  void withDownloads(async () => {});
  api.aiKeySaved().then((saved) => (aiState.keySaved = saved), console.error);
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

        <template v-else-if="section === 'updates'">
          <section class="pref-group">
            <h4>{{ t("prefs.groupRid") }}</h4>
            <PrefRow :label="t('prefs.checkRid')" for="pref-rid"><input id="pref-rid" v-model="prefs.checkUpdates" class="switch" type="checkbox" role="switch" /></PrefRow>
            <PrefRow :label="t('prefs.autoUpdate')" for="pref-auto">
              <input id="pref-auto" v-model="prefs.autoUpdate" class="switch" type="checkbox" role="switch" :disabled="!prefs.checkUpdates" />
            </PrefRow>
          </section>
          <section class="pref-group">
            <h4>{{ t("prefs.groupApps") }}</h4>
            <PrefRow :label="t('prefs.checkAppUpdates')" :desc="t('prefs.checkAppUpdatesDesc')" for="pref-apps">
              <input id="pref-apps" v-model="prefs.checkAppUpdates" class="switch" type="checkbox" role="switch" />
            </PrefRow>
          </section>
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
        </template>

        <template v-else-if="section === 'ai'">
          <p class="note">{{ t("prefs.aiHint") }}</p>
          <form class="pref-group" @submit.prevent="aiApply">
            <PrefRow :label="t('prefs.aiEnabled')" :desc="t('prefs.aiEnabledDesc')" for="pref-ai">
              <input id="pref-ai" v-model="ai.enabled" class="switch" type="checkbox" role="switch" />
            </PrefRow>
            <fieldset class="pref-fields" :disabled="!ai.enabled || aiState.busy">
              <PrefRow :label="bare('prefs.aiAddress')" wide for="pref-ai-url">
                <input id="pref-ai-url" v-model="ai.baseUrl" class="input" type="url" spellcheck="false" :placeholder="t('prefs.aiAddressHint')" />
              </PrefRow>
              <PrefRow :label="bare('prefs.aiModel')" wide for="pref-ai-model">
                <input id="pref-ai-model" v-model="ai.model" class="input" type="text" spellcheck="false" :placeholder="t('prefs.aiModelHint')" />
              </PrefRow>
              <PrefRow :label="bare('prefs.aiKey')" :desc="aiState.keySaved ? t('prefs.aiKeySaved') : undefined" wide for="pref-ai-key">
                <div class="with-button">
                  <input
                    id="pref-ai-key"
                    v-model="ai.key"
                    class="input"
                    type="password"
                    autocomplete="off"
                    :placeholder="aiState.keySaved ? '••••••••' : t('prefs.aiKeyHint')"
                  />
                  <button v-if="aiState.keySaved" type="button" class="btn" @click="aiClearKey">{{ t("prefs.aiKeyClear") }}</button>
                </div>
              </PrefRow>
            </fieldset>
            <p v-if="aiState.error" class="pref-error" role="alert">{{ aiState.error }}</p>
            <div class="pref-actions">
              <span v-if="aiState.done && !aiDirty" class="pref-ok" role="status">{{ t("prefs.saved") }}</span>
              <span class="spacer"></span>
              <button type="button" class="btn" :disabled="!aiDirty || aiState.busy" @click="aiRevert">{{ t("prefs.revert") }}</button>
              <button type="submit" class="btn primary" :disabled="!aiDirty || aiState.busy">{{ t("prefs.apply") }}</button>
            </div>
          </form>
        </template>
      </div>

      <footer class="prefs-foot">
        <p v-if="saveError" class="pref-error" role="alert">
          {{ t("prefs.saveFailed", saveError) }}
          <button type="button" class="btn" @click="savePrefs">{{ t("prefs.retry") }}</button>
        </p>
        <span class="spacer"></span>
        <button type="button" class="btn primary" autofocus @click="requestClose">{{ t("btn.close") }}</button>
      </footer>
    </div>
  </dialog>
</template>

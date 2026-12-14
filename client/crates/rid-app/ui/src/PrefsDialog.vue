<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { report } from "./actions";
import { api } from "./api";
import { type MsgKey, t } from "./i18n";
import { prefs } from "./prefs";
import RSelect from "./RSelect.vue";

const emit = defineEmits<{ close: [] }>();
const dialog = ref<HTMLDialogElement>();
const contextMenu = ref(false);

/** The provider is used once its address and model are filled in; unchecking clears them, key included. */
const aiWanted = ref(Boolean(prefs.ai.baseUrl.trim() || prefs.ai.model.trim()));
const aiEnabled = computed({
  get: () => aiWanted.value,
  set: (on: boolean) => {
    aiWanted.value = on;
    if (!on) {
      prefs.ai.baseUrl = "";
      prefs.ai.apiKey = "";
      prefs.ai.model = "";
    }
  },
});
const aiAddress = computed({ get: () => prefs.ai.baseUrl, set: (value: string) => (prefs.ai.baseUrl = value) });
const aiKey = computed({ get: () => prefs.ai.apiKey, set: (value: string) => (prefs.ai.apiKey = value) });
const aiModel = computed({ get: () => prefs.ai.model, set: (value: string) => (prefs.ai.model = value) });

// A new group of settings is one more entry here and one more block in the template.
const categories = ["interface", "list", "uninstaller", "update", "ai"] as const;
const category = ref<(typeof categories)[number]>("interface");

function toggleContextMenu() {
  const want = !contextMenu.value;
  api.setContextMenu(want, t("shell.trace"), t("shell.uninstall")).then(() => (contextMenu.value = want), report);
}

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
const updates = computed(() => [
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

onMounted(() => {
  dialog.value?.showModal();
  api.contextMenuEnabled().then((on) => (contextMenu.value = on), report);
});
</script>

<template>
  <dialog ref="dialog" class="dialog prefs" aria-labelledby="prefs-title" @close="emit('close')">
    <div class="prefs-body">
      <div class="prefs-nav" role="tablist" aria-orientation="vertical">
        <h2 id="prefs-title">{{ t("prefs.title") }}</h2>
        <button
          v-for="c in categories"
          :key="c"
          type="button"
          class="nav"
          role="tab"
          :class="{ active: category === c }"
          :aria-selected="category === c"
          @click="category = c"
        >
          {{ t(`prefs.${c}` as MsgKey) }}
        </button>
      </div>

      <div class="prefs-pane" role="tabpanel">
        <template v-if="category === 'interface'">
          <div class="form">
            <span>{{ t("prefs.language") }}</span>
            <RSelect v-model="prefs.lang" :options="languages" />
            <span>{{ t("prefs.scheme") }}</span>
            <RSelect v-model="prefs.theme" :options="themes" />
          </div>
          <label class="check"><input v-model="prefs.compact" type="checkbox" /> {{ t("prefs.compact") }}</label>
          <label class="check"><input type="checkbox" :checked="contextMenu" @change="toggleContextMenu" /> {{ t("prefs.contextMenu") }}</label>
        </template>

        <template v-else-if="category === 'list'">
          <label class="check"><input v-model="prefs.mark32" type="checkbox" /> {{ t("prefs.mark32") }}</label>
          <label class="check"><input v-model="prefs.highlightRecent" type="checkbox" /> {{ t("prefs.highlightRecent") }}</label>
          <label class="check"><input v-model="prefs.showUpdates" type="checkbox" /> {{ t("prefs.showUpdates") }}</label>
          <div class="form">
            <span>{{ t("prefs.updates") }}</span>
            <RSelect v-model="prefs.updates" :options="updates" :disabled="!prefs.showUpdates" />
          </div>
        </template>

        <template v-else-if="category === 'update'">
          <label class="check"><input v-model="prefs.checkUpdates" type="checkbox" /> {{ t("prefs.checkUpdates") }}</label>
          <label class="check"><input v-model="prefs.autoUpdate" type="checkbox" :disabled="!prefs.checkUpdates" /> {{ t("prefs.autoUpdate") }}</label>
        </template>

        <template v-else-if="category === 'uninstaller'">
          <label class="check"><input v-model="prefs.confirmUninstall" type="checkbox" /> {{ t("prefs.confirmUninstall") }}</label>
          <label class="check"><input v-model="prefs.quietUninstall" type="checkbox" /> {{ t("prefs.quietUninstall") }}</label>
          <div class="form">
            <span>{{ t("prefs.wizard") }}</span>
            <RSelect v-model="prefs.wizard" :options="wizard" />
            <span>{{ t("prefs.quarantine") }}</span>
            <RSelect v-model="prefs.quarantine" :options="retention" :disabled="prefs.permanentDelete" />
          </div>
          <label class="check"><input v-model="prefs.permanentDelete" type="checkbox" /> {{ t("prefs.permanentDelete") }}</label>
        </template>

        <template v-else-if="category === 'ai'">
          <p class="note">{{ t("prefs.aiHint") }}</p>
          <label class="check"><input v-model="aiEnabled" type="checkbox" /> {{ t("prefs.aiEnabled") }}</label>
          <div class="form" :style="aiEnabled ? undefined : { visibility: 'hidden' }">
            <span>{{ t("prefs.aiAddress") }}</span>
            <input v-model="aiAddress" class="input" type="url" spellcheck="false" :placeholder="t('prefs.aiAddressHint')" />
            <span>{{ t("prefs.aiKey") }}</span>
            <input v-model="aiKey" class="input" type="password" autocomplete="off" :placeholder="t('prefs.aiKeyHint')" />
            <span>{{ t("prefs.aiModel") }}</span>
            <input v-model="aiModel" class="input" type="text" spellcheck="false" :placeholder="t('prefs.aiModelHint')" />
          </div>
        </template>

        <span class="spacer"></span>
        <form method="dialog" class="dialog-buttons">
          <span class="spacer"></span>
          <button class="btn primary" autofocus>{{ t("btn.ok") }}</button>
        </form>
      </div>
    </div>
  </dialog>
</template>

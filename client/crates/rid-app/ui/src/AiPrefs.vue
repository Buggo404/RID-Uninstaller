<script setup lang="ts">
import { computed, nextTick, onMounted, reactive, ref, watch } from "vue";
import { type AiField, advancedCount, fromForm, sameServer, toForm } from "./aiForm";
import { type AiModel, aiReason, api } from "./api";
import { type MsgKey, t } from "./i18n";
import ModelPicker from "./ModelPicker.vue";
import PrefRow from "./PrefRow.vue";
import { prefs, saveError, savePrefs } from "./prefs";
import { defaults } from "./prefsSchema";
import RSelect from "./RSelect.vue";
import { confirmBox } from "./ui";

/* The provider is edited as a whole and takes effect when it is applied; the key goes to Credential Manager. */
const form = reactive(toForm(prefs.ai));
const key = ref("");
const keyShown = ref(false);
const keySaved = ref(false);
const error = ref("");
const busy = ref(false);
const done = ref(false);
const advanced = ref(false);
const result = computed(() => fromForm(form));
const dirty = computed(() => key.value.trim() !== "" || JSON.stringify(result.value.ai) !== JSON.stringify(fromForm(toForm(prefs.ai)).ai) || result.value.wrong.length > 0);
const isWrong = (field: AiField) => result.value.wrong.includes(field);
const changed = computed(() => advancedCount(result.value.ai));
/** The stored key belongs to the address it was stored for. */
const movedAway = computed(() => keySaved.value && !key.value.trim() && !!form.baseUrl.trim() && !sameServer(form.baseUrl, prefs.ai.baseUrl));
const draft = () => ({ ...result.value.ai, apiKey: key.value });

const reasoning = computed(() => (["", "none", "low", "medium", "high"] as const).map((value) => ({ value, label: t(`ai.reason${value || "Auto"}` as MsgKey) })));

/* The provider's models. An answer for settings that were changed meanwhile is dropped. */
const picker = ref<InstanceType<typeof ModelPicker>>();
const models = reactive({ list: [] as AiModel[], busy: false, error: "", note: "" });
let asked = 0;
let listedAt = "";
async function fetchModels() {
  const mine = ++asked;
  Object.assign(models, { busy: true, error: "", note: "" });
  try {
    const found = await api.aiModels(draft());
    if (mine !== asked) return;
    form.baseUrl = found.baseUrl;
    models.list = found.models;
    listedAt = found.baseUrl;
    models.note = found.models.length ? t("ai.modelsFound", found.models.length) : t("ai.noList");
    // The change of address above would otherwise count as an edit and clear the list again.
    await nextTick();
    if (found.models.length) setTimeout(() => picker.value?.show());
  } catch (e) {
    if (mine === asked) models.error = aiReason(String(e));
  } finally {
    if (mine === asked) models.busy = false;
  }
}
watch(
  () => [form.baseUrl, key.value],
  () => {
    if (models.busy) return;
    Object.assign(models, { error: "", note: "" });
    if (!sameServer(form.baseUrl, listedAt)) models.list = [];
  },
);
/** A length the provider states is taken over, unless one was typed. */
let fromList = "";
function onPick(m: AiModel) {
  if (form.context.trim() && form.context !== fromList) return;
  form.context = fromList = m.context && m.context >= 2048 ? String(m.context) : "";
}

const trial = reactive({ busy: false, error: "", ok: "", plain: false });
async function runTrial() {
  Object.assign(trial, { busy: true, error: "", ok: "", plain: false });
  const before = JSON.stringify(draft());
  try {
    const { milliseconds, well_formed } = await api.aiTrial(draft());
    if (before === JSON.stringify(draft())) Object.assign(trial, { ok: t("ai.trialOk", (milliseconds / 1000).toFixed(1)), plain: !well_formed });
  } catch (e) {
    if (before === JSON.stringify(draft())) trial.error = aiReason(String(e));
  } finally {
    trial.busy = false;
  }
}
watch([form, key], () => {
  if (!trial.busy) Object.assign(trial, { error: "", ok: "", plain: false });
  error.value = "";
});

function resetAdvanced() {
  const { enabled, baseUrl, model } = form;
  Object.assign(form, toForm(defaults.ai), { enabled, baseUrl, model });
}

function revert() {
  asked++;
  Object.assign(form, toForm(prefs.ai));
  Object.assign(models, { busy: false, error: "", note: "" });
  key.value = "";
  error.value = "";
}

async function apply() {
  error.value = "";
  done.value = false;
  if (!form.enabled) {
    // Switched off, nothing else has to be right; what cannot be used as typed stays as it was.
    const kept = fromForm(toForm(prefs.ai)).ai;
    if (result.value.wrong.length) Object.assign(form, toForm({ ...kept, enabled: false }));
  } else if (result.value.wrong.length) {
    advanced.value = true;
    error.value = t("ai.checkNumbers");
    return;
  } else if (await api.aiProblem(form.baseUrl.trim(), form.model.trim()).catch(() => "?")) {
    error.value = t("prefs.aiInvalid");
    return;
  }
  if (form.enabled && movedAway.value && !(await confirmBox(t("ai.keyMoveAsk")))) return;
  busy.value = true;
  try {
    if (key.value.trim()) {
      await api.aiKeySet(key.value);
      keySaved.value = true;
      key.value = "";
    }
    prefs.ai = result.value.ai;
    await savePrefs();
    if (saveError.value) throw saveError.value;
    Object.assign(form, toForm(prefs.ai));
    done.value = true;
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

async function clearKey() {
  if (!(await confirmBox(t("prefs.aiKeyClearAsk")))) return;
  try {
    await api.aiKeyClear();
    keySaved.value = false;
    key.value = "";
  } catch (e) {
    error.value = String(e);
  }
}

/** The dialog's footer has the buttons. */
defineExpose({ dirty, busy, done, error, revert });

onMounted(() => api.aiKeySaved().then((saved) => (keySaved.value = saved), console.error));
</script>

<template>
  <form id="ai-prefs" class="ai-prefs" novalidate @submit.prevent="dirty && !busy && apply()">
    <section class="pref-group">
      <PrefRow :label="t('prefs.aiEnabled')" :desc="t(form.enabled ? 'prefs.aiHint' : 'prefs.aiEnabledDesc')" for="pref-ai">
        <input id="pref-ai" v-model="form.enabled" class="switch" type="checkbox" role="switch" />
      </PrefRow>
    </section>

    <template v-if="form.enabled">
      <section class="pref-group">
        <div class="field">
          <label for="pref-ai-url">{{ t("prefs.aiAddress") }}</label>
          <input id="pref-ai-url" v-model="form.baseUrl" class="input" type="url" autocomplete="off" spellcheck="false" :disabled="busy" :placeholder="t('prefs.aiAddressHint')" />
        </div>
        <div class="field">
          <label for="pref-ai-key">{{ t("prefs.aiKey") }}</label>
          <div class="with-button">
            <div class="key-box">
              <input
                id="pref-ai-key"
                v-model="key"
                class="input"
                :type="keyShown ? 'text' : 'password'"
                autocomplete="off"
                spellcheck="false"
                :disabled="busy"
                :placeholder="keySaved ? '••••••••••••' : t('prefs.aiKeyHint')"
              />
              <button v-if="key" type="button" class="picker-arrow" :aria-label="t(keyShown ? 'ai.keyHide' : 'ai.keyShow')" :title="t(keyShown ? 'ai.keyHide' : 'ai.keyShow')" @click="keyShown = !keyShown">
                <svg viewBox="0 0 24 24" aria-hidden="true">
                  <path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z" />
                  <path v-if="keyShown" d="M4 4l16 16" />
                </svg>
              </button>
            </div>
            <button v-if="keySaved" type="button" class="btn" :disabled="busy" @click="clearKey">{{ t("ai.keyClear") }}</button>
          </div>
          <p v-if="movedAway" class="field-note warn">{{ t("ai.keyMoved") }}</p>
          <p v-else-if="keySaved" class="field-note">{{ t("prefs.aiKeySaved") }}</p>
        </div>
        <div class="field">
          <label for="pref-ai-model">{{ t("prefs.aiModel") }}</label>
          <div class="with-button">
            <ModelPicker ref="picker" v-model="form.model" input-id="pref-ai-model" :models="models.list" :disabled="busy" :placeholder="t('prefs.aiModelHint')" @pick="onPick" />
            <button type="button" class="btn" :disabled="busy || models.busy || !form.baseUrl.trim()" :aria-busy="models.busy" @click="fetchModels">
              {{ t(models.busy ? "ai.modelsFetching" : "ai.modelsFetch") }}
            </button>
          </div>
          <p v-if="models.error" class="field-note bad" role="alert">{{ models.error }}</p>
          <p v-else-if="models.note" class="field-note" role="status">{{ models.note }}</p>
        </div>
        <div class="ai-trial">
          <div class="pref-text">
            <span v-if="trial.busy" class="trial-line" role="status"><i class="dot wait"></i>{{ t("ai.trialBusy") }}</span>
            <span v-else-if="trial.error" class="trial-line bad" role="alert"><i class="dot"></i><span>{{ trial.error }}</span></span>
            <span v-else-if="trial.ok" class="trial-line" role="status">
              <i class="dot" :class="trial.plain ? 'warn' : 'ok'"></i><span>{{ trial.plain ? t("ai.trialPlain") : trial.ok }}</span>
            </span>
            <span v-else class="pref-desc">{{ t("ai.trialDesc") }}</span>
          </div>
          <button type="button" class="btn" :disabled="busy || trial.busy || !form.baseUrl.trim() || !form.model.trim()" @click="runTrial">{{ t("ai.trial") }}</button>
        </div>
      </section>

      <details class="pref-more" :open="advanced" @toggle="advanced = ($event.target as HTMLDetailsElement).open">
        <summary>
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M6 4.5 9.5 8 6 11.5" /></svg>
          <span>{{ t("ai.advanced") }}</span>
          <span v-if="changed" class="chip">{{ t("ai.advancedChanged", changed) }}</span>
        </summary>
        <div class="pref-group">
          <PrefRow :label="t('ai.context')" :desc="t('ai.contextDesc')" for="pref-ai-context">
            <input id="pref-ai-context" v-model="form.context" class="input short" type="text" autocomplete="off" :aria-invalid="isWrong('context') || undefined" :disabled="busy" :placeholder="t('ai.auto')" />
          </PrefRow>
          <PrefRow :label="t('ai.output')" :desc="t('ai.outputDesc')" for="pref-ai-output">
            <input id="pref-ai-output" v-model="form.output" class="input short" type="text" autocomplete="off" :aria-invalid="isWrong('output') || undefined" :disabled="busy" :placeholder="t('ai.auto')" />
          </PrefRow>
          <PrefRow :label="t('ai.temperature')" :desc="t('ai.temperatureDesc')" for="pref-ai-temperature">
            <input id="pref-ai-temperature" v-model="form.temperature" class="input short" type="text" inputmode="decimal" autocomplete="off" :aria-invalid="isWrong('temperature') || undefined" :disabled="busy" :placeholder="t('ai.auto')" />
          </PrefRow>
          <PrefRow :label="t('ai.reasoning')" :desc="t('ai.reasoningDesc')">
            <RSelect v-model="form.reasoning" class="short" :options="reasoning" :disabled="busy" :label="t('ai.reasoning')" />
          </PrefRow>
          <PrefRow :label="t('ai.json')" :desc="t('ai.jsonDesc')" for="pref-ai-json">
            <input id="pref-ai-json" v-model="form.jsonMode" class="switch" type="checkbox" role="switch" :disabled="busy" />
          </PrefRow>
          <PrefRow :label="t('ai.timeout')" :desc="t('ai.timeoutDesc')" for="pref-ai-timeout">
            <input id="pref-ai-timeout" v-model="form.timeout" class="input short" type="text" inputmode="numeric" autocomplete="off" :aria-invalid="isWrong('timeout') || undefined" :disabled="busy" :placeholder="String(defaults.ai.timeoutSeconds)" />
          </PrefRow>
          <PrefRow :label="t('ai.proxy')" :desc="t('ai.proxyDesc')" for="pref-ai-proxy">
            <input id="pref-ai-proxy" v-model="form.systemProxy" class="switch" type="checkbox" role="switch" :disabled="busy" />
          </PrefRow>
          <div v-if="changed || result.wrong.length" class="more-foot">
            <button type="button" class="link" @click="resetAdvanced">{{ t("ai.advancedReset") }}</button>
          </div>
        </div>
      </details>
    </template>
  </form>
</template>

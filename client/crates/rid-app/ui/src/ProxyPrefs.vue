<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from "vue";
import { report } from "./actions";
import { type ProxyTrial, type WingetProxy, api, isDeclined, localMessage } from "./api";
import { lang, locales, t } from "./i18n";
import PrefRow from "./PrefRow.vue";
import { prefs, saveError, savePrefs } from "./prefs";
import { fromForm, pace, sameAccount, splitAddress, toForm } from "./proxyForm";
import Segmented from "./Segmented.vue";

/* How updates reach the internet. Automatic and off apply at once; what is typed by hand when it is applied. */
const form = reactive(toForm(prefs.proxy));
const password = ref("");
const passwordShown = ref(false);
const passwordSaved = ref(false);
const system = ref<string | null>(null);
const winget = ref<WingetProxy>("allowed");
const loaded = ref(false);
const error = ref("");
const busy = ref(false);
const done = ref(false);
const checked = ref(false);

const result = computed(() => fromForm(form));
const keepsPassword = computed(() => passwordSaved.value && sameAccount(result.value.proxy, prefs.proxy) && !!form.username.trim());
const dirty = computed(() => form.mode === "manual" && (password.value !== "" || JSON.stringify(result.value.proxy) !== JSON.stringify(prefs.proxy)));
const isWrong = (field: "host" | "port") => checked.value && result.value.wrong.includes(field);
const modes = computed(() => (["auto", "manual", "off"] as const).map((value) => ({ value, label: t(`proxy.${value}`) })));

async function readState() {
  const state = await api.proxyState();
  system.value = state.system;
  passwordSaved.value = state.password_saved;
  winget.value = state.winget;
  loaded.value = true;
}

watch(
  () => form.mode,
  async (mode) => {
    clearTrial();
    done.value = false;
    error.value = "";
    if (mode === "manual" || prefs.proxy.mode === mode) return;
    // The address stays, for the next time it is wanted.
    prefs.proxy = { ...prefs.proxy, mode };
    await savePrefs();
    done.value = !saveError.value;
  },
);

function onAddress() {
  const parts = splitAddress(form.host);
  if (parts) Object.assign(form, parts);
}

function revert() {
  Object.assign(form, toForm(prefs.proxy));
  password.value = "";
  error.value = "";
  checked.value = false;
}

async function apply() {
  checked.value = true;
  error.value = "";
  done.value = false;
  if (result.value.wrong.length) return void (error.value = t("proxy.incomplete"));
  busy.value = true;
  try {
    const next = result.value.proxy;
    // One that was stored for another proxy or name must not be sent to this one.
    if (password.value || (passwordSaved.value && !keepsPassword.value)) await api.proxyPassword(next.username ? password.value : "");
    prefs.proxy = next;
    await savePrefs();
    if (saveError.value) throw saveError.value;
    Object.assign(form, toForm(next));
    password.value = "";
    checked.value = false;
    done.value = true;
    await readState();
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

/* The trial, with the settings as they stand in the form. */
const trial = reactive({ busy: false, result: null as ProxyTrial | null, error: "", detail: "" });
let asked = 0;
function clearTrial() {
  asked++;
  Object.assign(trial, { busy: false, result: null, error: "", detail: "" });
}
watch(() => [form.host, form.port, form.username, password.value], clearTrial);
async function runTrial() {
  checked.value = true;
  clearTrial();
  if (result.value.wrong.length) return void (trial.error = t("proxy.incomplete"));
  const mine = ++asked;
  trial.busy = true;
  try {
    const found = await api.proxyTrial(result.value.proxy, password.value);
    if (mine === asked) trial.result = found;
  } catch (e) {
    if (mine !== asked) return;
    const [code, ...detail] = String(e).split("\n");
    trial.error = localMessage(code);
    trial.detail = detail.join("\n");
  } finally {
    if (mine === asked) trial.busy = false;
  }
}
const place = computed(() => {
  const r = trial.result;
  if (!r) return "";
  let [country, english] = [r.country, ""];
  try {
    country = new Intl.DisplayNames([locales[lang.value]], { type: "region" }).of(r.country) ?? r.country;
    english = new Intl.DisplayNames(["en"], { type: "region" }).of(r.country) ?? "";
  } catch {
    // Not a country code: shown as it came.
  }
  // Hong Kong and Singapore are their own city.
  return r.city && !english.startsWith(r.city) ? `${country} · ${r.city}` : country;
});

/* WinGet uses a proxy entered by hand only after an administrator has allowed that. */
const wingetBusy = ref(false);
async function allowWinget(allowed: boolean) {
  wingetBusy.value = true;
  try {
    winget.value = await api.wingetProxy(allowed);
  } catch (e) {
    if (!isDeclined(String(e))) report(e);
  } finally {
    wingetBusy.value = false;
  }
}

defineExpose({ dirty, busy, done, error, revert });
onMounted(() => readState().catch(console.error));
</script>

<template>
  <form id="proxy-prefs" class="pref-group proxy" novalidate @submit.prevent="dirty && !busy && apply()">
    <h4>{{ t("proxy.title") }}</h4>
    <PrefRow :label="t('proxy.mode')" :desc="t('proxy.desc')">
      <Segmented v-model="form.mode" :options="modes" :label="t('proxy.mode')" />
    </PrefRow>

    <p v-if="form.mode === 'auto'" class="proxy-found" role="status">
      <i class="dot" :class="system ? 'ok' : 'wait'"></i>
      <span v-if="system">{{ t("proxy.found") }} <b>{{ system }}</b></span>
      <span v-else>{{ loaded ? t("proxy.none") : t("proxy.looking") }}</span>
    </p>
    <p v-else-if="form.mode === 'off'" class="proxy-found"><i class="dot wait"></i><span>{{ t("proxy.offDesc") }}</span></p>

    <div v-else class="proxy-fields">
      <div class="field">
        <label for="proxy-host">{{ t("proxy.host") }}</label>
        <input id="proxy-host" v-model="form.host" class="input" type="text" autocomplete="off" spellcheck="false" placeholder="127.0.0.1" :disabled="busy" :aria-invalid="isWrong('host') || undefined" @change="onAddress" />
      </div>
      <div class="field">
        <label for="proxy-port">{{ t("proxy.port") }}</label>
        <input id="proxy-port" v-model="form.port" class="input" type="text" inputmode="numeric" maxlength="5" autocomplete="off" placeholder="7890" :disabled="busy" :aria-invalid="isWrong('port') || undefined" />
      </div>
      <div class="field">
        <label for="proxy-user">{{ t("proxy.user") }} <small>{{ t("proxy.optional") }}</small></label>
        <input id="proxy-user" v-model="form.username" class="input" type="text" autocomplete="off" spellcheck="false" :disabled="busy" />
      </div>
      <div class="field">
        <label for="proxy-password">{{ t("proxy.password") }} <small>{{ t("proxy.optional") }}</small></label>
        <div class="key-box">
          <input
            id="proxy-password"
            v-model="password"
            class="input"
            :type="passwordShown ? 'text' : 'password'"
            autocomplete="new-password"
            spellcheck="false"
            :disabled="busy || !form.username.trim()"
            :placeholder="keepsPassword ? '••••••••' : ''"
          />
          <button v-if="password" type="button" class="picker-arrow" :aria-label="t(passwordShown ? 'proxy.hide' : 'proxy.show')" :title="t(passwordShown ? 'proxy.hide' : 'proxy.show')" @click="passwordShown = !passwordShown">
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z" />
              <path v-if="passwordShown" d="M4 4l16 16" />
            </svg>
          </button>
        </div>
      </div>
      <p class="field-note proxy-kind">{{ t("proxy.kind") }}</p>
    </div>

    <div v-if="form.mode === 'manual' && winget !== 'missing' && loaded" class="proxy-winget" :class="winget">
      <i class="dot" :class="winget === 'allowed' ? 'ok' : 'warn'"></i>
      <span>{{ t(`proxy.winget_${winget}`) }}</span>
      <button v-if="winget === 'not_allowed'" type="button" class="btn" :disabled="wingetBusy" @click="allowWinget(true)">{{ t("proxy.allow") }}</button>
      <button v-else-if="winget === 'allowed'" type="button" class="link" :disabled="wingetBusy" @click="allowWinget(false)">{{ t("proxy.disallow") }}</button>
    </div>

    <div class="proxy-trial" :class="{ open: trial.busy || trial.result || trial.error }">
      <div class="proxy-trial-head">
        <span class="pref-text">
          <span>{{ t(form.mode === "off" || (form.mode === "auto" && !system) ? "proxy.testDirect" : "proxy.test") }}</span>
          <span class="pref-desc">{{ t("proxy.testDesc") }}</span>
        </span>
        <button type="button" class="btn" :disabled="trial.busy || busy" @click="runTrial">{{ t(trial.busy ? "proxy.testing" : trial.result || trial.error ? "proxy.testAgain" : "proxy.testRun") }}</button>
      </div>

      <div v-if="trial.busy" class="proxy-result" aria-hidden="true">
        <dl><div v-for="n in 3" :key="n"><dt><i class="loading-line short"></i></dt><dd><i class="loading-line"></i></dd></div></dl>
      </div>
      <div v-else-if="trial.error" class="proxy-result bad" role="alert">
        <i class="dot"></i>
        <div>
          <strong>{{ trial.error }}</strong>
          <p v-if="trial.detail">{{ trial.detail }}</p>
        </div>
      </div>
      <div v-else-if="trial.result" class="proxy-result" role="status">
        <dl>
          <div>
            <dt>{{ t("proxy.exit") }}</dt>
            <dd class="copy">{{ trial.result.ip }}</dd>
            <dd class="sub">{{ trial.result.address ? t("proxy.via", trial.result.address) : t("proxy.direct") }}</dd>
          </div>
          <div>
            <dt>{{ t("proxy.region") }}</dt>
            <dd>{{ place || "—" }}</dd>
            <dd v-if="trial.result.provider" class="sub" :title="trial.result.provider">{{ trial.result.provider }}</dd>
          </div>
          <div>
            <dt>{{ t("proxy.delay") }}</dt>
            <dd class="delay" :class="pace(trial.result.milliseconds)">{{ trial.result.milliseconds }} <small>ms</small></dd>
            <dd class="sub">{{ t(`proxy.pace_${pace(trial.result.milliseconds)}`) }}</dd>
          </div>
        </dl>
        <ul :aria-label="t('proxy.sites')">
          <li v-for="s in trial.result.sites" :key="s.name" :class="s.milliseconds === null ? 'bad' : pace(s.milliseconds / 3)">
            <i class="dot" :class="s.milliseconds === null ? '' : 'ok'"></i>{{ s.name }}<span>{{ s.milliseconds === null ? t("proxy.blocked") : `${s.milliseconds} ms` }}</span>
          </li>
        </ul>
      </div>
    </div>
  </form>
</template>

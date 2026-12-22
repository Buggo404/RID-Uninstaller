<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, useId } from "vue";
import { shortTokens } from "./aiForm";
import type { AiModel } from "./api";
import { t } from "./i18n";
import { listPlace } from "./ui";

/** A model by name: typed freely, or picked from the provider's list, which typing narrows. */
const props = defineProps<{ models: AiModel[]; inputId: string; placeholder: string; disabled?: boolean; invalid?: boolean }>();
const emit = defineEmits<{ pick: [model: AiModel] }>();
const model = defineModel<string>({ required: true });
const open = ref(false);
/** Until something is typed the whole list shows, whatever is in the field already. */
const typed = ref(false);
const active = ref(-1);
const input = ref<HTMLInputElement>();
const box = ref<HTMLElement>();
const list = ref<HTMLUListElement>();
const id = useId();
const place = ref<Record<string, string>>({});
const SHOWN = 200;

const found = computed(() => {
  const words = typed.value ? model.value.toLowerCase().split(/\s+/).filter(Boolean) : [];
  return props.models.filter((m) => words.every((w) => m.id.toLowerCase().includes(w)));
});
const shown = computed(() => found.value.slice(0, SHOWN));

function reposition() {
  if (box.value) place.value = listPlace(box.value, Math.min(Math.max(shown.value.length, 1) * 30 + 8, 288));
}

function onOutsideScroll(e: Event) {
  if (!list.value?.contains(e.target as Node)) close();
}

function show(all: boolean) {
  if (props.disabled || !props.models.length) return;
  if (all) typed.value = false;
  active.value = typed.value ? (shown.value.length ? 0 : -1) : shown.value.findIndex((m) => m.id === model.value.trim());
  reposition();
  if (!open.value) {
    open.value = true;
    addEventListener("scroll", onOutsideScroll, true);
    addEventListener("resize", close);
  }
  nextTick(reveal);
}

function close() {
  open.value = false;
  removeEventListener("scroll", onOutsideScroll, true);
  removeEventListener("resize", close);
}

function reveal() {
  if (active.value >= 0) list.value?.children[active.value]?.scrollIntoView({ block: "nearest" });
}

function pick(found: AiModel) {
  model.value = found.id;
  typed.value = false;
  close();
  emit("pick", found);
}

function onInput() {
  typed.value = true;
  show(false);
}

function onKey(e: KeyboardEvent) {
  if (!open.value) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      show(true);
    }
    return;
  }
  const n = shown.value.length;
  if (e.key === "Tab") return close();
  if (e.key === "Enter" && active.value < 0) return close();
  if (!["ArrowDown", "ArrowUp", "Enter", "Escape"].includes(e.key)) return;
  // Handled here, so that Esc closes the list and not the dialog, and Enter does not apply the form.
  e.preventDefault();
  e.stopPropagation();
  if (e.key === "Escape") return close();
  if (e.key === "Enter") return pick(shown.value[active.value]);
  if (n) active.value = (active.value + (e.key === "ArrowDown" ? 1 : active.value < 0 ? n : n - 1)) % n;
  nextTick(reveal);
}

function onFocusOut(e: FocusEvent) {
  if (!(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) close();
}

function toggle() {
  input.value?.focus();
  if (open.value) close();
  else show(true);
}

onUnmounted(close);
defineExpose({ show: () => (input.value?.focus(), show(true)) });
</script>

<template>
  <div ref="box" class="select model-picker" :class="{ open }" @focusout="onFocusOut">
    <input
      :id="inputId"
      ref="input"
      v-model="model"
      class="input"
      type="text"
      autocomplete="off"
      spellcheck="false"
      role="combobox"
      aria-autocomplete="list"
      :aria-expanded="open"
      :aria-controls="open ? id : undefined"
      :aria-activedescendant="open && active >= 0 ? `${id}-${active}` : undefined"
      :aria-invalid="invalid || undefined"
      :disabled="disabled"
      :placeholder="placeholder"
      @input="onInput"
      @keydown="onKey"
    />
    <button v-if="models.length" type="button" class="picker-arrow" tabindex="-1" :disabled="disabled" :aria-label="t('ai.modelList')" @mousedown.prevent @click="toggle">
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 6.5 8 10l3.5-3.5" /></svg>
    </button>
    <Transition name="pop">
      <ul v-if="open" :id="id" ref="list" class="select-list" role="listbox" :aria-label="t('ai.modelList')" :style="place">
        <li
          v-for="(m, i) in shown"
          :id="`${id}-${i}`"
          :key="m.id"
          role="option"
          :aria-selected="m.id === model.trim()"
          :class="{ active: i === active }"
          :title="m.id"
          @mousemove="active = i"
          @mousedown.prevent="pick(m)"
        >
          <span class="model-id">{{ m.id }}</span>
          <span v-if="m.context" class="model-context">{{ shortTokens(m.context) }}</span>
        </li>
        <li v-if="!found.length" class="model-none" role="presentation">{{ t("ai.modelNone") }}</li>
        <li v-if="found.length > shown.length" class="model-none" role="presentation">{{ t("ai.modelMore", found.length - shown.length) }}</li>
      </ul>
    </Transition>
  </div>
</template>

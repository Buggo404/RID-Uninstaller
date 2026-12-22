<script setup lang="ts" generic="T extends string">
import { computed, nextTick, onUnmounted, ref, useId } from "vue";
import { listPlace } from "./ui";

const props = defineProps<{ options: { value: T; label: string }[]; disabled?: boolean; label?: string }>();
const model = defineModel<T>({ required: true });
const open = ref(false);
const active = ref(0);
const trigger = ref<HTMLButtonElement>();
const list = ref<HTMLUListElement>();
const id = useId();
const current = computed(() => props.options.find((o) => o.value === model.value));
const place = ref<Record<string, string>>({});

function position() {
  if (trigger.value) place.value = listPlace(trigger.value, Math.min(props.options.length * 28 + 8, 320));
}

/** Anything that moves the trigger moves it away from the list: the list closes. */
function onOutsideScroll(e: Event) {
  if (!list.value?.contains(e.target as Node)) close();
}

function close() {
  open.value = false;
  removeEventListener("scroll", onOutsideScroll, true);
  removeEventListener("resize", close);
}

function toggle() {
  if (props.disabled) return;
  if (open.value) return close();
  active.value = Math.max(0, props.options.findIndex((o) => o.value === model.value));
  position();
  open.value = true;
  addEventListener("scroll", onOutsideScroll, true);
  addEventListener("resize", close);
  nextTick(reveal);
}

function reveal() {
  list.value?.children[active.value]?.scrollIntoView({ block: "nearest" });
}

function pick(value: T) {
  model.value = value;
  close();
  trigger.value?.focus();
}

function onKey(e: KeyboardEvent) {
  const opens = ["ArrowDown", "ArrowUp", "Enter", " "].includes(e.key);
  if (!open.value) {
    if (opens) {
      e.preventDefault();
      toggle();
    }
    return;
  }
  if (e.key === "Tab") return close();
  if (e.key !== "Escape" && e.key !== "Home" && e.key !== "End" && !opens) return;
  // Handled here, so that Esc closes the list and not the dialog around it.
  e.preventDefault();
  e.stopPropagation();
  const n = props.options.length;
  if (e.key === "Escape") return close();
  if (e.key === "ArrowDown") active.value = (active.value + 1) % n;
  else if (e.key === "ArrowUp") active.value = (active.value + n - 1) % n;
  else if (e.key === "Home") active.value = 0;
  else if (e.key === "End") active.value = n - 1;
  else return pick(props.options[active.value].value);
  nextTick(reveal);
}

function onFocusOut(e: FocusEvent) {
  if (!(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) close();
}

onUnmounted(close);
</script>

<template>
  <div class="select" :class="{ open }" @focusout="onFocusOut">
    <button
      ref="trigger"
      type="button"
      class="select-trigger"
      role="combobox"
      aria-haspopup="listbox"
      :aria-expanded="open"
      :aria-controls="open ? id : undefined"
      :aria-activedescendant="open ? `${id}-${active}` : undefined"
      :aria-label="label ? `${label}: ${current?.label ?? ''}` : current?.label"
      :disabled="disabled"
      :title="current?.label"
      @click="toggle"
      @keydown="onKey"
    >
      <span>{{ current?.label }}</span>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 6.5 8 10l3.5-3.5" /></svg>
    </button>
    <Transition name="pop">
      <ul v-if="open" :id="id" ref="list" class="select-list" role="listbox" :style="place">
        <li
          v-for="(o, i) in options"
          :id="`${id}-${i}`"
          :key="o.value"
          role="option"
          :aria-selected="o.value === model"
          :class="{ active: i === active }"
          :title="o.label"
          @mouseenter="active = i"
          @mousedown.prevent="pick(o.value)"
        >
          {{ o.label }}
        </li>
      </ul>
    </Transition>
  </div>
</template>

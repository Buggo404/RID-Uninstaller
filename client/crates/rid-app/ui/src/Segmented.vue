<script setup lang="ts" generic="T extends string">
/** One of a few choices, all in sight. */
const props = defineProps<{ options: { value: T; label: string }[]; label: string }>();
const model = defineModel<T>({ required: true });

function onKey(e: KeyboardEvent) {
  const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
  if (!step) return;
  e.preventDefault();
  const n = props.options.length;
  const at = (props.options.findIndex((o) => o.value === model.value) + step + n) % n;
  model.value = props.options[at].value;
  (e.currentTarget as HTMLElement).querySelectorAll("button")[at].focus();
}
</script>

<template>
  <div class="segmented" role="radiogroup" :aria-label="label" :style="{ '--n': options.length, '--at': options.findIndex((o) => o.value === model) }" @keydown="onKey">
    <button v-for="o in options" :key="o.value" type="button" role="radio" :aria-checked="o.value === model" :tabindex="o.value === model ? 0 : -1" @click="model = o.value">{{ o.label }}</button>
  </div>
</template>

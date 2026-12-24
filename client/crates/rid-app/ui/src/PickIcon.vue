<script setup lang="ts">
/** The icon of a row, which turns into a check mark when the row is picked. The keyboard picks with Space on the list. */
defineProps<{ on: boolean; hint?: string }>();
defineEmits<{ pick: [e: MouseEvent] }>();
</script>

<template>
  <span class="pick" :class="{ on }" :title="hint" @click.stop="$emit('pick', $event)" @dblclick.stop>
    <slot />
    <span class="pick-mark" aria-hidden="true"><svg viewBox="0 0 16 16"><path d="M3.5 8.5l3 3 6-7" /></svg></span>
  </span>
</template>

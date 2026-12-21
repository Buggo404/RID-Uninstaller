<script setup lang="ts">
/** One setting: its name and an optional explanation on the left, the control on the right (below when `wide`). */
defineProps<{ label: string; desc?: string; wide?: boolean; danger?: boolean; for?: string }>();
</script>

<template>
  <div class="pref-row" :class="{ wide, danger }">
    <div class="pref-text">
      <label v-if="$props.for" :for="$props.for" class="pref-label">{{ label }}</label>
      <span v-else class="pref-label">{{ label }}</span>
      <span v-if="desc" class="pref-desc">{{ desc }}</span>
    </div>
    <div class="pref-control"><slot /></div>
  </div>
</template>

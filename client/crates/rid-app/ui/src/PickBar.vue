<script setup lang="ts">
import { ref, watch } from "vue";
import { t } from "./i18n";

/** What is picked and what can be done with it, floating over the end of the list. */
const props = defineProps<{ show: boolean; text: string }>();
defineEmits<{ clear: [] }>();
/** Kept while the bar fades out, when nothing is picked any more. */
const shown = ref(props.text);
watch(() => [props.show, props.text] as const, ([show, text]) => show && (shown.value = text));
</script>

<template>
  <div class="pick-dock">
    <Transition name="pick-bar">
      <div v-if="show" class="pick-bar" role="toolbar" :aria-label="shown">
        <button type="button" class="pick-clear" :title="`${t('pick.clear')} (Esc)`" :aria-label="t('pick.clear')" @click="$emit('clear')">
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" /></svg>
        </button>
        <span class="pick-text" role="status">{{ shown }}</span>
        <slot />
      </div>
    </Transition>
  </div>
</template>

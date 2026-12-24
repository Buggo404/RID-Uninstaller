<script setup lang="ts">
import { computed, ref, watch } from "vue";
import type { SourceName } from "./api";
import { iconOf } from "./store";

/** The icon of the program a package belongs to; for packages without one, a tile that tells the source. */
const props = defineProps<{ id: string; source: SourceName; name: string; icon?: string }>();
const TOOLS: Partial<Record<SourceName, string>> = { npm: "JS", pip: "Py", cargo: "Rs", dotnet: ".N", vcpkg: "C+" };
const src = computed(() => props.icon || iconOf(props.id));
const broken = ref(false);
watch(src, () => (broken.value = false));
const letter = computed(() => TOOLS[props.source] ?? ([...props.name.trim()].find((c) => /[\p{L}\p{N}]/u.test(c)) ?? "?").toUpperCase());
</script>

<template>
  <img v-if="src && !broken" class="app-icon" :src="src" alt="" @error="broken = true" />
  <span v-else class="app-icon source-tile" :class="`src-${source}`" aria-hidden="true">{{ letter }}</span>
</template>

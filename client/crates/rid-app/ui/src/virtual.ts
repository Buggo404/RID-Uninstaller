import { type Ref, computed, onUnmounted, reactive, ref, watch } from "vue";

/**
 * Which rows of a long list are in view. Only those (plus a margin) are put on the page, so thousands scroll
 * like fifty and only the icons that are seen are asked for. Every row is `rowH` high; `head` is what
 * stays at the top of the list, `foot` how much of its end is covered.
 */
export function useVirtual(el: Ref<HTMLElement | undefined>, count: () => number, rowH: () => number, head = 0, foot = () => 0) {
  const MARGIN = 8;
  const top = ref(0);
  const height = ref(800);
  const last = computed(() => Math.min(count(), Math.ceil((top.value + height.value) / rowH()) + MARGIN));
  // A list that got shorter is scrolled up by the browser only afterwards.
  const first = computed(() => Math.max(0, Math.min(Math.floor(top.value / rowH()), count() - Math.ceil(height.value / rowH())) - MARGIN));

  const resized = new ResizeObserver(([entry]) => (height.value = entry.contentRect.height));
  watch(
    el,
    (now, before) => {
      if (before) resized.unobserve(before);
      if (now) resized.observe(now);
      top.value = now?.scrollTop ?? 0;
    },
    { immediate: true, flush: "post" },
  );
  onUnmounted(() => resized.disconnect());

  /** Scrolls just far enough, or puts the row in the middle. */
  function reveal(index: number, center = false) {
    const list = el.value;
    if (!list || index < 0) return;
    const at = index * rowH();
    if (center) list.scrollTop = Math.max(0, at + head - (list.clientHeight - rowH()) / 2);
    else if (at < list.scrollTop) list.scrollTop = at;
    else if (at + rowH() + head + foot() > list.scrollTop + list.clientHeight) list.scrollTop = at + rowH() + head + foot() - list.clientHeight;
  }

  return reactive({ first, last, reveal, onScroll: () => (top.value = el.value?.scrollTop ?? 0) });
}

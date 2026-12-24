import { ref } from "vue";
import type { Question } from "./api";
import type { MenuItem } from "./MenuList.vue";

export interface Prompt {
  text: string;
  confirm: boolean;
  resolve: (ok: boolean) => void;
}

/** The message or question currently on screen; rendered by PromptDialog. */
export const prompt = ref<Prompt | null>(null);

let last: Promise<unknown> = Promise.resolve();

/** Prompts are shown one after another, never on top of each other. */
function show(text: string, confirm: boolean): Promise<boolean> {
  const shown = last.then(
    () =>
      new Promise<boolean>((resolve) => {
        prompt.value = {
          text,
          confirm,
          resolve: (ok) => {
            prompt.value = null;
            resolve(ok);
          },
        };
      }),
  );
  last = shown;
  return shown;
}

export const notify = (text: string) => show(text, false);
export const confirmBox = (text: string) => show(text, true);

/**
 * Where a list opens for `trigger`: placed against the window rather than inside its parent, so a scrolling
 * settings page or a dialog's edge never cuts it off; near the bottom of the window it opens upwards.
 */
export function listPlace(trigger: HTMLElement, wanted: number): Record<string, string> {
  const box = trigger.getBoundingClientRect();
  const below = innerHeight - box.bottom - 8;
  const above = box.top - 8;
  const up = below < wanted && above > below;
  const room = Math.max(96, up ? above : below);
  return {
    position: "fixed",
    left: `${Math.max(8, Math.min(box.left, innerWidth - 8 - Math.max(box.width, 160)))}px`,
    minWidth: `${box.width}px`,
    maxHeight: `${Math.min(wanted, room)}px`,
    ...(up ? { top: "auto", bottom: `${innerHeight - box.top + 4}px`, transformOrigin: "bottom" } : { top: `${box.bottom + 4}px` }),
  };
}

/** The page Preferences is open at; `null` while it is closed. */
export const prefsPage = ref<"general" | "list" | "uninstall" | "apps" | "ai" | null>(null);

/** The context menu on screen. `host` is the open dialog it belongs to: nothing outside a modal dialog can be clicked. */
export const menu = ref<{ x: number; y: number; items: MenuItem[]; host: Element } | null>(null);

export function showMenu(e: MouseEvent, items: MenuItem[]) {
  const height = items.reduce((sum, item) => sum + (item.sep ? 9 : 28), 8);
  menu.value = {
    x: Math.max(4, Math.min(e.clientX, innerWidth - 232)),
    y: Math.max(4, Math.min(e.clientY, innerHeight - height - 4)),
    items,
    host: (e.target as Element).closest("dialog") ?? document.body,
  };
}

/** The question the AI dialog is open for. */
export const asking = ref<{ title: string; icon?: string; question: Question } | null>(null);

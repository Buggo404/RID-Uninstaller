/** The AI provider's settings as typed, and turning them into what is saved. No imports of the window's: tested on its own. */
import { type Prefs, aiLimits, defaults } from "./prefsSchema.ts";

export type AiSettings = Prefs["ai"];

/** Numbers are text while they are edited; empty means that the provider decides. */
export interface AiForm {
  enabled: boolean;
  baseUrl: string;
  model: string;
  context: string;
  output: string;
  temperature: string;
  reasoning: AiSettings["reasoning"];
  jsonMode: boolean;
  timeout: string;
  systemProxy: boolean;
}

export function toForm(ai: AiSettings): AiForm {
  const number = (n: number, unset: number) => (n === unset ? "" : String(n));
  return {
    enabled: ai.enabled,
    baseUrl: ai.baseUrl,
    model: ai.model,
    context: number(ai.contextTokens, 0),
    output: number(ai.maxTokens, 0),
    temperature: number(ai.temperature, -1),
    reasoning: ai.reasoning,
    jsonMode: ai.jsonMode,
    timeout: number(ai.timeoutSeconds, defaults.ai.timeoutSeconds),
    systemProxy: ai.systemProxy,
  };
}

/** `131072`, `128k`, `1M`, `128,000`. `null` when it is none of these. */
export function parseTokens(text: string): number | null {
  const found = /^(\d+(?:\.\d+)?)\s*([km]?)$/i.exec(text.trim().replace(/(\d)[,_\s](?=\d{3}(\D|$))/g, "$1"));
  if (!found) return null;
  const n = Number(found[1]) * ({ k: 1000, m: 1_000_000 }[found[2].toLowerCase()] ?? 1);
  return Number.isInteger(Math.round(n * 1000) / 1000) ? Math.round(n) : null;
}

/** 131072 → `131K`, 1048576 → `1M`: for a list, where the magnitude matters. */
export function shortTokens(n: number): string {
  if (n < 1000) return String(n);
  if (n < 999_500) return `${Math.round(n / 1000)}K`;
  return `${Math.round(n / 100_000) / 10}M`;
}

export type AiField = "context" | "output" | "temperature" | "timeout";

/** What the form comes to, with the fields that cannot be used as typed. */
export function fromForm(form: AiForm): { ai: AiSettings; wrong: AiField[] } {
  const wrong: AiField[] = [];
  const number = (field: AiField, unset: number, limits: readonly [number, number], parse: (text: string) => number | null) => {
    const text = form[field].trim();
    if (!text) return unset;
    const n = parse(text);
    if (n !== null && n >= limits[0] && n <= limits[1]) return n;
    wrong.push(field);
    return unset;
  };
  const plain = (text: string) => (/^\d+([.,]\d+)?$/.test(text) ? Number(text.replace(",", ".")) : null);
  const whole = (text: string) => (/^\d+$/.test(text) ? Number(text) : null);
  const ai: AiSettings = {
    enabled: form.enabled,
    baseUrl: form.baseUrl.trim(),
    model: form.model.trim(),
    contextTokens: number("context", 0, aiLimits.contextTokens, parseTokens),
    maxTokens: number("output", 0, aiLimits.maxTokens, parseTokens),
    temperature: number("temperature", -1, aiLimits.temperature, plain),
    reasoning: form.reasoning,
    jsonMode: form.jsonMode,
    timeoutSeconds: number("timeout", defaults.ai.timeoutSeconds, aiLimits.timeoutSeconds, whole),
    systemProxy: form.systemProxy,
  };
  // The question itself needs some of the context.
  if (ai.contextTokens && ai.maxTokens > ai.contextTokens - 1000) wrong.push("output");
  return { ai, wrong };
}

/** How many of the advanced settings differ from the defaults. */
export function advancedCount(ai: AiSettings): number {
  const keys = ["contextTokens", "maxTokens", "temperature", "reasoning", "jsonMode", "timeoutSeconds", "systemProxy"] as const;
  return keys.filter((k) => ai[k] !== defaults.ai[k]).length;
}

/** Whether two addresses are the same server; a stored key is only used for the one it was stored for. */
export function sameServer(a: string, b: string): boolean {
  const origin = (url: string) => (URL.canParse(url.trim()) ? new URL(url.trim()).origin : url.trim());
  return origin(a) === origin(b);
}

/** The proxy as typed. No imports of the window's: tested on its own. */
import { type Prefs, defaults } from "./prefsSchema.ts";

export type ProxySettings = Prefs["proxy"];

export interface ProxyForm {
  mode: ProxySettings["mode"];
  host: string;
  port: string;
  username: string;
}

export type ProxyField = "host" | "port";

export const toForm = (p: ProxySettings): ProxyForm => ({ mode: p.mode, host: p.host, port: p.port ? String(p.port) : "", username: p.username });

/** `http://127.0.0.1:7890/` pasted into the address goes into both fields; `null` when it is only a host. */
export function splitAddress(text: string): { host: string; port: string } | null {
  const found = /^\s*(?:https?:\/\/)?(\[[0-9a-f:]+\]|[^\s:/@]+):(\d{1,5})\/?\s*$/i.exec(text);
  return found && { host: found[1], port: found[2] };
}

export function fromForm(form: ProxyForm): { proxy: ProxySettings; wrong: ProxyField[] } {
  const host = form.host.trim() || defaults.proxy.host;
  const port = /^\d{1,5}$/.test(form.port.trim()) ? Number(form.port) : 0;
  const wrong: ProxyField[] = [];
  if (form.mode === "manual") {
    if (!/^(\[[0-9a-f:]+\]|[a-z0-9._-]+|[0-9a-f]*:[0-9a-f:]+)$/i.test(host) || host.startsWith("-")) wrong.push("host");
    if (port < 1 || port > 65535) wrong.push("port");
  }
  return { proxy: { mode: form.mode, host, port: port > 65535 ? 0 : port, username: form.username.trim() }, wrong };
}

/** A stored password belongs to one proxy and one name. */
export const sameAccount = (a: ProxySettings, b: ProxySettings) => a.host === b.host && a.port === b.port && a.username === b.username;

/** How a delay feels: up to here fine, up to there bearable. */
export const pace = (ms: number) => (ms < 300 ? "good" : ms < 800 ? "fair" : "slow");

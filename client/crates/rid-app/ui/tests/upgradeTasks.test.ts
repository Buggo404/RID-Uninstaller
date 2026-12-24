import assert from "node:assert/strict";
import { test } from "node:test";
import { type Task, applyEvent, newTask, reset, retryable, share, stepsOf } from "../src/upgradeTasks.ts";

const task = (id: string) => newTask({ id, source: "winget", name: id, installed: "1", available: "2" });
const output = (id: string, o: { lines?: string[]; status?: string; done?: number; total?: number; percent?: number; phase?: "preparing" | "downloading" | "installing" | "queued" }) => ({
  kind: "output" as const,
  id,
  lines: o.lines ?? [],
  status: o.status ?? null,
  progress: o.total ? { done: o.done ?? 0, total: o.total } : null,
  percent: o.percent ?? null,
  phase: o.phase ?? null,
});

test("progress and speed come only from what was reported", () => {
  const [a] = [task("a")];
  const list: Task[] = [a];
  applyEvent(list, { kind: "start", id: "a" }, 0);
  applyEvent(list, output("a", { lines: ["Downloading"] }), 0);
  assert.equal(a.progress, null);
  applyEvent(list, output("a", { done: 0, total: 4000 }), 1000);
  assert.deepEqual([a.progress, a.speed], [{ done: 0, total: 4000 }, null]);
  applyEvent(list, output("a", { done: 2000, total: 4000 }), 2000);
  assert.equal(a.speed, 2000);
  // Complete: the installer runs now, and nobody knows how far it is.
  applyEvent(list, output("a", { done: 4000, total: 4000 }), 3000);
  assert.deepEqual([a.progress, a.speed, a.state], [null, null, "running"]);
});

test("a second download starts its speed afresh", () => {
  const list = [task("a")];
  applyEvent(list, output("a", { done: 900, total: 1000 }), 0);
  applyEvent(list, output("a", { done: 10, total: 5000 }), 1000);
  assert.equal(list[0].speed, null);
});

test("the log keeps the newest lines and says how many are gone", () => {
  const list = [task("a")];
  for (let i = 0; i < 12; i++) applyEvent(list, output("a", { lines: Array.from({ length: 50 }, (_, n) => `${i * 50 + n}`) }), i);
  assert.deepEqual([list[0].log.length, list[0].dropped, list[0].log[0], list[0].log.at(-1)], [500, 100, "100", "599"]);
});

test("each outcome is kept apart, and a retry starts clean", () => {
  const list = [task("a"), task("b"), task("c")];
  const end = { exit_code: null, reboot: false, advice: null, message: "", folder: null };
  applyEvent(list, { kind: "end", id: "a", ...end, state: "failed", exit_code: 5, advice: "in_use" }, 0);
  applyEvent(list, { kind: "end", id: "b", ...end, state: "current" }, 0);
  applyEvent(list, { kind: "end", id: "c", ...end, state: "not_run" }, 0);
  applyEvent(list, { kind: "start", id: "unknown" }, 0);
  assert.deepEqual(list.filter(retryable).map((t) => t.id), ["a", "c"]);
  assert.equal(list[0].advice, "in_use");
  reset(list[0]);
  assert.deepEqual([list[0].state, list[0].exitCode, list[0].advice, list[0].to], ["waiting", null, null, "2"]);
});

test("the phases fill the bar one after another", () => {
  const list = [task("a")];
  const steps = () => stepsOf(list[0]).map((s) => [s.key, s.state, s.percent]);
  applyEvent(list, { kind: "start", id: "a" }, 0);
  assert.deepEqual(steps(), [["downloading", "todo", 0], ["installing", "todo", 0]]);
  applyEvent(list, output("a", { phase: "downloading" }), 10);
  assert.deepEqual(steps()[0], ["downloading", "now", null], "nobody knows how far it is yet");
  applyEvent(list, output("a", { done: 25, total: 100 }), 20);
  assert.deepEqual([steps()[0], share(list[0])], [["downloading", "now", 25], 0.125]);
  applyEvent(list, output("a", { done: 100, total: 100 }), 30);
  assert.deepEqual([steps()[0], list[0].progress], [["downloading", "now", 100], null]);
  applyEvent(list, output("a", { phase: "installing", lines: ["Starting"] }), 40);
  assert.deepEqual(steps(), [["downloading", "done", 100], ["installing", "now", null]]);
  applyEvent(list, output("a", { phase: "queued" }), 45);
  assert.deepEqual(steps(), [["downloading", "done", 100], ["installing", "now", null]], "waiting for another installer undoes nothing");
  applyEvent(list, output("a", { phase: "installing" }), 40);
  applyEvent(list, output("a", { percent: 50 }), 50);
  assert.deepEqual([steps()[1], share(list[0]), list[0].phaseAt], [["installing", "now", 50], 0.75, 40]);
  assert.equal(stepsOf(list[0], true).length, 1, "a copy that is saved is not installed");
});

test("a tool that does not tell its phases has one bar", () => {
  const npm = newTask({ id: "n", source: "npm", name: "n", installed: "1", available: "2" });
  assert.deepEqual(stepsOf(npm).map((s) => [s.key, s.percent]), [["working", null]]);
});

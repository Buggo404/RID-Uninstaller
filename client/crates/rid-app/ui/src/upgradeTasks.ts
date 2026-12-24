/**
 * What is known about each update of a run, built up from the backend's events.
 * Pure: no Vue, no backend, so it is tested on its own.
 */

import type { SourceName } from "./api";

export type TaskState = "waiting" | "running" | "done" | "current" | "failed" | "cancelled" | "not_run";

export type Advice =
  | "in_use"
  | "installer_busy"
  | "network"
  | "disk_full"
  | "needs_admin"
  | "hash"
  | "pinned"
  | "not_applicable"
  | "other_installer"
  | "reboot"
  | "declined";

/** Told by the package manager; `queued` while another installation has to finish first. */
export type Phase = "preparing" | "downloading" | "installing" | "queued";

export interface Progress {
  done: number;
  total: number;
}

export interface UpgradeResult {
  id: string;
  state: Exclude<TaskState, "waiting" | "running">;
  exit_code: number | null;
  reboot: boolean;
  advice: Advice | null;
  message: string;
  /** Where a copy was saved. */
  folder: string | null;
}

export type UpgradeEvent =
  | { kind: "start"; id: string }
  | { kind: "output"; id: string; lines: string[]; status: string | null; progress: Progress | null; percent: number | null; phase: Phase | null }
  | ({ kind: "end" } & UpgradeResult);

export interface Task {
  id: string;
  source: SourceName;
  name: string;
  from: string;
  to: string;
  state: TaskState;
  exitCode: number | null;
  reboot: boolean;
  advice: Advice | null;
  message: string;
  folder: string | null;
  log: string[];
  /** Lines no longer kept: the log holds the newest ones. */
  dropped: number;
  /** The line the package manager keeps rewriting. */
  status: string;
  /** A download under way, in bytes; only while the package manager reports one. */
  progress: Progress | null;
  phase: Phase;
  phaseAt: number | null;
  /** How far the phase is, 0 to 100, when that is known. */
  percent: number | null;
  /** Bytes per second over the last few seconds, once there is enough to tell. */
  speed: number | null;
  samples: { at: number; done: number }[];
  startedAt: number | null;
  /** Kept from before the update: afterwards the program can be another entry in the list. */
  icon: string;
}

const LOG_LINES = 500;
const SPEED_WINDOW = 3000;

export const newTask = (u: { id: string; source: SourceName; name: string; installed: string; available: string }, icon = ""): Task => ({
  id: u.id,
  source: u.source,
  name: u.name,
  from: u.installed,
  to: u.available,
  state: "waiting",
  exitCode: null,
  reboot: false,
  advice: null,
  message: "",
  folder: null,
  log: [],
  dropped: 0,
  status: "",
  progress: null,
  phase: "preparing",
  phaseAt: null,
  percent: null,
  speed: null,
  samples: [],
  startedAt: null,
  icon,
});

export const retryable = (t: Task) => t.state === "failed" || t.state === "cancelled" || t.state === "not_run";
export const finished = (t: Task) => t.state !== "waiting" && t.state !== "running";

/** Back to the start for another try. */
export const reset = (t: Task) => Object.assign(t, newTask({ id: t.id, source: t.source, name: t.name, installed: t.from, available: t.to }, t.icon));

/** A download's progress and what is needed to tell its speed. */
export type Meter = Pick<Task, "progress" | "speed" | "samples">;

export function setProgress(task: Meter, progress: Progress | null, now: number) {
  // A download that is complete is over: what follows has no measure.
  if (!progress || progress.done >= progress.total) {
    Object.assign(task, { progress: null, speed: null, samples: [] });
    return;
  }
  const last = task.samples.at(-1);
  if (task.progress?.total !== progress.total || (last && progress.done < last.done)) task.samples = [];
  task.progress = progress;
  task.samples.push({ at: now, done: progress.done });
  while (task.samples.length > 2 && now - task.samples[0].at > SPEED_WINDOW) task.samples.shift();
  const first = task.samples[0];
  task.speed = now - first.at >= 500 ? ((progress.done - first.done) * 1000) / (now - first.at) : null;
}

export function applyEvent(tasks: Task[], event: UpgradeEvent, now: number) {
  const task = tasks.find((t) => t.id === event.id);
  if (!task) return;
  if (event.kind === "start") {
    task.state = "running";
    task.startedAt = task.phaseAt = now;
  } else if (event.kind === "output") {
    task.log.push(...event.lines);
    const extra = task.log.length - LOG_LINES;
    if (extra > 0) {
      task.log.splice(0, extra);
      task.dropped += extra;
    }
    if (event.status !== null) task.status = event.status;
    else if (event.lines.length) task.status = "";
    if (event.phase && event.phase !== task.phase) {
      setProgress(task, null, now);
      Object.assign(task, { phase: event.phase, phaseAt: now, percent: null });
    }
    if (event.progress || event.lines.length) setProgress(task, event.progress, now);
    if (event.progress) task.percent = Math.floor((event.progress.done * 100) / event.progress.total);
    else if (event.percent !== null) task.percent = event.percent;
  } else {
    setProgress(task, null, now);
    Object.assign(task, { state: event.state, exitCode: event.exit_code, reboot: event.reboot, advice: event.advice, message: event.message, folder: event.folder, status: "" });
  }
}

/** The sources that say when the download is over and the installation begins. */
const TELLS_PHASES: SourceName[] = ["winget", "pip", "chocolatey", "scoop"];

export interface Step {
  key: "downloading" | "installing" | "working";
  state: "todo" | "now" | "done";
  /** 0 to 100, or `null` when nobody knows. */
  percent: number | null;
}

/** The parts of an update for its progress bar. A tool that does not tell its phases has one part only. */
export function stepsOf(task: Pick<Task, "source" | "phase" | "percent" | "state">, saving = false): Step[] {
  if (!TELLS_PHASES.includes(task.source)) return [{ key: "working", state: "now", percent: task.percent }];
  // Whoever waits for another installation has its own download behind it.
  const at = task.phase === "installing" || task.phase === "queued" ? 1 : task.phase === "downloading" ? 0 : -1;
  const step = (key: Step["key"], n: number): Step => ({ key, state: n < at ? "done" : n === at ? "now" : "todo", percent: n < at ? 100 : n === at ? task.percent : 0 });
  return saving ? [step("downloading", 0)] : [step("downloading", 0), step("installing", 1)];
}

/** How much of a task is done, 0 to 1, for the bar over all of them. */
export function share(task: Pick<Task, "source" | "phase" | "percent" | "state">, saving = false): number {
  if (task.state === "waiting") return 0;
  if (task.state !== "running") return 1;
  const steps = stepsOf(task, saving);
  return steps.reduce((sum, s) => sum + (s.state === "todo" ? 0 : (s.percent ?? 0)), 0) / (100 * steps.length);
}

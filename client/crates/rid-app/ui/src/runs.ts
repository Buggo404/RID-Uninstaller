/**
 * Uninstalling several programs one after another, keeping what became of each.
 * Pure: no Vue, no backend, so it is tested on its own.
 */

export type RunState = "waiting" | "running" | "done" | "failed" | "cancelled" | "not_run";

export interface Run {
  id: string;
  name: string;
  state: RunState;
  exitCode: number | null;
  /** Why it could not be run, in the backend's words. */
  message: string;
  /** Whether the program was still in the installed list afterwards; `null` when that was not checked. */
  stillInstalled: boolean | null;
}

export interface Outcome {
  exit_code: number;
  cancelled: boolean;
  still_installed: boolean;
}

export const newRun = (app: { id: string; name: string }): Run => ({
  id: app.id,
  name: app.name,
  state: "waiting",
  exitCode: null,
  message: "",
  stillInstalled: null,
});

/**
 * Runs what is not done yet, in the given order. A program that fails does not keep the others from
 * their turn. The rest is left alone when `stop` says so, or after an error `fatal` recognises.
 */
export async function runInOrder(runs: Run[], work: (run: Run) => Promise<Outcome>, stop: () => boolean, fatal: (message: string) => boolean) {
  const queue = runs.filter((r) => r.state !== "done");
  for (const run of queue) Object.assign(run, { ...newRun(run) });
  let stopped = false;
  for (const run of queue) {
    if (stopped || stop()) {
      run.state = "not_run";
      continue;
    }
    run.state = "running";
    try {
      const r = await work(run);
      run.exitCode = r.exit_code;
      run.stillInstalled = r.still_installed;
      // The exit code decides nothing: uninstallers return what they like, the installed list does not lie.
      run.state = r.cancelled ? "cancelled" : r.still_installed ? "failed" : "done";
    } catch (e) {
      run.state = "failed";
      run.message = String(e);
      stopped = fatal(run.message);
    }
  }
}

/** Windows error codes are read in hexadecimal, installers' own small ones are not. */
export const exitText = (code: number) => (code > 0xffff ? `0x${code.toString(16).toUpperCase().padStart(8, "0")}` : String(code));

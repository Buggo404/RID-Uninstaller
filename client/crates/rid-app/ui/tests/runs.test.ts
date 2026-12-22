import assert from "node:assert/strict";
import { test } from "node:test";
import { exitText, newRun, runInOrder } from "../src/runs.ts";

const runs = (...ids: string[]) => ids.map((id) => newRun({ id, name: id }));
const ok = { exit_code: 0, cancelled: false, still_installed: false };
const never = () => false;

test("one after another, in order, and a failure does not stop the others", async () => {
  const list = runs("a", "b", "c", "d");
  const order: string[] = [];
  let active = 0;
  await runInOrder(
    list,
    async (r) => {
      assert.equal(++active, 1);
      order.push(r.id);
      await new Promise((done) => setTimeout(done, 1));
      active--;
      if (r.id === "a") throw "no such file";
      if (r.id === "b") return { exit_code: 2, cancelled: false, still_installed: true };
      if (r.id === "c") return { exit_code: 1, cancelled: true, still_installed: true };
      return { ...ok, exit_code: 3010 };
    },
    never,
    never,
  );
  assert.deepEqual(order, ["a", "b", "c", "d"]);
  assert.deepEqual(list.map((r) => r.state), ["failed", "failed", "cancelled", "done"]);
  assert.deepEqual(list.map((r) => r.exitCode), [null, 2, 1, 3010]);
  assert.equal(list[0].message, "no such file");
});

test("a retry leaves finished programs alone and forgets the earlier error", async () => {
  const list = runs("a", "b");
  await runInOrder(list, async (r) => (r.id === "a" ? ok : Promise.reject("x")), never, never);
  const again: string[] = [];
  await runInOrder(list, async (r) => (again.push(r.id), ok), never, never);
  assert.deepEqual(again, ["b"]);
  assert.deepEqual(list.map((r) => [r.state, r.message]), [["done", ""], ["done", ""]]);
});

test("stopping and a refused administrator prompt leave the rest untouched", async () => {
  const stopped = runs("a", "b");
  let stop = false;
  await runInOrder(stopped, async () => ((stop = true), ok), () => stop, never);
  assert.deepEqual(stopped.map((r) => r.state), ["done", "not_run"]);
  const declined = runs("a", "b");
  await runInOrder(declined, async () => Promise.reject("declined"), never, (m) => m === "declined");
  assert.deepEqual(declined.map((r) => r.state), ["failed", "not_run"]);
});

test("exit codes", () => {
  assert.equal(exitText(3010), "3010");
  assert.equal(exitText(0x80070643), "0x80070643");
});

import assert from "node:assert/strict";
import { test } from "node:test";
import { defaults, migrate } from "../src/prefsSchema.ts";
import { fromForm, sameAccount, splitAddress, toForm } from "../src/proxyForm.ts";

const typed = (change: object) => fromForm({ ...toForm(defaults.proxy), mode: "manual", ...change });

test("an address pasted whole is split", () => {
  assert.deepEqual(splitAddress(" http://127.0.0.1:7890/ "), { host: "127.0.0.1", port: "7890" });
  assert.deepEqual(splitAddress("[::1]:8080"), { host: "[::1]", port: "8080" });
  assert.deepEqual([splitAddress("127.0.0.1"), splitAddress("http://me:pw@h:1")], [null, null]);
});

test("an empty address is this computer, and only a real port will do", () => {
  assert.deepEqual(typed({ host: " ", port: "7890" }), { proxy: { mode: "manual", host: "127.0.0.1", port: 7890, username: "" }, wrong: [] });
  assert.deepEqual(typed({ port: "" }).wrong, ["port"]);
  assert.deepEqual(typed({ host: "a b", port: "70000" }).wrong, ["host", "port"]);
  assert.deepEqual(typed({ host: "-x", port: "1" }).wrong, ["host"]);
  assert.deepEqual(fromForm({ mode: "auto", host: "a b", port: "x", username: "" }).wrong, []);
});

test("a stored password belongs to one proxy and one name", () => {
  const a = typed({ port: "1", username: "me" }).proxy;
  assert.ok(sameAccount(a, { ...a, mode: "auto" }));
  assert.ok(!sameAccount(a, { ...a, port: 2 }) && !sameAccount(a, { ...a, username: "you" }) && !sameAccount(a, { ...a, host: "h" }));
});

test("saved values out of range fall back", () => {
  assert.deepEqual([defaults.parallelUpdates, defaults.proxy.mode, defaults.proxy.host], [false, "auto", "127.0.0.1"]);
  const p = migrate({ parallelUpdates: true, parallelCount: 40, proxy: { mode: "socks", host: "h", port: 99999, username: 3 } });
  assert.deepEqual([p.parallelUpdates, p.parallelCount], [true, 3]);
  assert.deepEqual(p.proxy, { mode: "auto", host: "h", port: 0, username: "" });
});

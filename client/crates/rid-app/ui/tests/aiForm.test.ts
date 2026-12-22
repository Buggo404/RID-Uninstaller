import assert from "node:assert/strict";
import { test } from "node:test";
import { advancedCount, fromForm, parseTokens, sameServer, shortTokens, toForm } from "../src/aiForm.ts";
import { defaults, migrate } from "../src/prefsSchema.ts";

test("token counts are read the way people write them", () => {
  assert.deepEqual(["8192", " 128k", "1M", "128,000", "1 048 576", "1.5k"].map(parseTokens), [8192, 128000, 1_000_000, 128000, 1_048_576, 1500]);
  assert.deepEqual(["", "abc", "-5", "1,5", "12 k k", "1.2345k"].map(parseTokens), [null, null, null, null, null, null]);
  assert.deepEqual([512, 4096, 131072, 999_999, 1_048_576, 2_500_000].map(shortTokens), ["512", "4K", "131K", "1M", "1M", "2.5M"]);
});

test("settings survive the form, and an untouched form is the defaults", () => {
  assert.deepEqual(fromForm(toForm(defaults.ai)), { ai: defaults.ai, wrong: [] });
  const ai = { ...defaults.ai, enabled: true, baseUrl: "https://x/v1", model: "m", contextTokens: 32768, maxTokens: 800, temperature: 0, reasoning: "low" as const, jsonMode: true, timeoutSeconds: 300, systemProxy: false };
  assert.deepEqual(fromForm(toForm(ai)), { ai, wrong: [] });
  assert.equal(advancedCount(ai), 7);
  assert.equal(advancedCount(defaults.ai), 0);
});

test("what cannot be used is pointed out", () => {
  const wrong = (change: object) => fromForm({ ...toForm(defaults.ai), ...change }).wrong;
  assert.deepEqual(wrong({ context: "100", output: "x", temperature: "2.5", timeout: "5" }), ["context", "output", "temperature", "timeout"]);
  assert.deepEqual(wrong({ temperature: "0,7", timeout: "900" }), []);
  assert.deepEqual(wrong({ context: "4096", output: "4096" }), ["output"]);
});

test("saved numbers out of range fall back, one by one", () => {
  const { ai } = migrate({ ai: { enabled: true, baseUrl: "https://x/v1", model: "m", contextTokens: 5, maxTokens: 900.5, temperature: 0.3, timeoutSeconds: 1e9, reasoning: "extreme", systemProxy: "no" } });
  assert.deepEqual(ai, { ...defaults.ai, enabled: true, baseUrl: "https://x/v1", model: "m", temperature: 0.3 });
});

test("a key is for one server only", () => {
  assert.ok(sameServer("https://API.example.com:443/v1/", "https://api.example.com/v2"));
  assert.ok(!sameServer("https://api.example.com/v1", "https://api.example.com.evil.example/v1"));
  assert.ok(!sameServer("http://nas:1", "http://nas:2"));
});

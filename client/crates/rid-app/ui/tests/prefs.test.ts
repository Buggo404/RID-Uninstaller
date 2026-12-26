import assert from "node:assert/strict";
import { test } from "node:test";
import { defaults, migrate } from "../src/prefsSchema.ts";

test("no file gives the defaults", () => {
  assert.deepEqual(migrate(null), defaults);
});

test("0.2 preferences keep their values and turn the AI provider on when filled in", () => {
  const old = {
    lang: "ru",
    theme: "dark",
    quarantine: "90",
    columns: { size: false, extra: true },
    ai: { baseUrl: "https://api.example.com/v1", apiKey: "sk-x", model: "m" },
    tables: { programs: { order: ["name"], widths: { name: 200 } } },
    unknown: 1,
  };
  const p = migrate(old);
  assert.equal(p.lang, "ru");
  assert.equal(p.theme, "dark");
  assert.equal(p.quarantine, "90");
  assert.equal(p.columns.size, false);
  assert.equal(p.columns.date, true);
  assert.equal("extra" in p.columns, false);
  assert.deepEqual(p.ai, { ...defaults.ai, enabled: true, baseUrl: "https://api.example.com/v1", model: "m" });
  assert.equal("apiKey" in p.ai, false);
  assert.deepEqual(p.tables.programs.widths, { name: 200 });
  assert.equal("unknown" in p, false);
  assert.equal(p.globalSearch, false);
  assert.equal(p.checkAppUpdates, false);
});

test("an empty provider stays off, an explicit switch wins", () => {
  assert.equal(migrate({ ai: { baseUrl: "", model: "" } }).ai.enabled, false);
  assert.equal(migrate({ ai: { enabled: false, baseUrl: "https://x/v1", model: "m" } }).ai.enabled, false);
});

test("values of the wrong type or outside the choices fall back to the default", () => {
  const p = migrate({ lang: "fr", theme: 3, compact: "yes", quarantine: "1", downloadKeep: "0", downloadFolder: 5, ai: { enabled: "on" } });
  assert.equal(p.lang, "auto");
  assert.equal(p.theme, "auto");
  assert.equal(migrate({ startPage: "nowhere" }).startPage, "apps");
  assert.equal(migrate({ startPage: "all" }).startPage, "all");
  assert.equal(p.compact, false);
  assert.equal(p.quarantine, "30");
  assert.deepEqual([p.downloadKeep, p.downloadFolder], ["never", ""]);
  assert.equal(p.ai.enabled, false);
});

test("migrating does not share objects with the defaults", () => {
  const p = migrate({});
  p.columns.size = false;
  assert.equal(defaults.columns.size, true);
});

import assert from "node:assert/strict";
import { test } from "node:test";
import { type Found, preselected, removableUnseen, selectAll } from "../src/review.ts";

const sure: Found = { certain: true, evidence: "install_location", documents: 0 };
const usage: Found = { certain: false, evidence: "usage_record", documents: 0 };
const sharedName: Found = { certain: false, evidence: "name_match", documents: 0 };
const documents: Found = { certain: false, evidence: "install_location", documents: 2 };
const calm = { permanent: false, forced: false, running: false };

test("only what is certain is selected unless all is asked for", () => {
  const marks = (mode: "certain" | "all" | "auto") => [sure, usage, sharedName, documents].map((l) => preselected(l, mode));
  assert.deepEqual(marks("certain"), [true, false, false, false]);
  assert.deepEqual(marks("all"), [true, true, true, false]);
  assert.deepEqual(marks("auto"), [true, true, false, false]);
});

test("the list is skipped only when that is chosen and there is something to remove", () => {
  assert.equal(removableUnseen([sure, usage], "auto", calm), true);
  assert.equal(removableUnseen([usage], "auto", calm), true);
  assert.equal(removableUnseen([sure], "all", calm), false);
  assert.equal(removableUnseen([sure], "certain", calm), false);
  assert.equal(removableUnseen([], "auto", calm), false);
});

test("documents and doubtful finds bring the list back", () => {
  assert.equal(removableUnseen([sure, documents], "auto", calm), false);
  assert.equal(removableUnseen([sure, sharedName], "auto", calm), false);
});

test("permanent deletion, forced removal and running programs bring the list back", () => {
  for (const now of [{ permanent: true }, { forced: true }, { running: true }]) assert.equal(removableUnseen([sure], "auto", { ...calm, ...now }), false);
});

test("select all takes everything shown except folders, which are asked about", () => {
  const [key, link, full, empty] = [
    { id: "key", category: "registry" },
    { id: "link", category: "shortcut" },
    { id: "full", category: "folder" },
    { id: "empty", category: "folder" },
  ];
  const ids = (shown: (typeof key)[], ...ticked: string[]) => {
    const { clear, tick, ask } = selectAll(shown, new Set(ticked));
    return [clear, tick.map((o) => o.id).join(), ask.map((o) => o.id).join()];
  };
  const all = [full, empty, key, link];
  assert.deepEqual(ids(all), [false, "key,link", "full,empty"]);
  assert.deepEqual(ids(all, "key", "full"), [false, "key,link", "empty"]);
  // The next click clears, also when the folders were declined.
  assert.deepEqual(ids(all, "key", "link"), [true, "", ""]);
  assert.deepEqual(ids(all, "key", "link", "full", "empty"), [true, "", ""]);
  // Only folders shown: nothing is ticked without asking.
  assert.deepEqual(ids([full, empty]), [false, "", "full,empty"]);
  assert.deepEqual(ids([full, empty], "full"), [false, "", "empty"]);
  assert.deepEqual(ids([full, empty], "full", "empty"), [true, "", ""]);
  // A tick that the search hides does not count.
  assert.deepEqual(ids([key], "link"), [false, "key", ""]);
});

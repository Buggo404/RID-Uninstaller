import assert from "node:assert/strict";
import { test } from "node:test";
import { pinyin } from "pinyin-pro";
import { cachedPinyin, highlight, rank, score } from "../src/search.ts";

const py = cachedPinyin(pinyin as unknown as (text: string, options: object) => string[]);
const f = (name: string, extra: string[] = [], pinyinExtra?: string[]) => ({ name, extra, pinyinExtra });

test("微信 is found by its name, full pinyin and initials", () => {
  assert.equal(score("微信", f("微信"), py), 1000);
  assert.ok(score("weixin", f("微信"), py) > 0);
  assert.ok(score("wx", f("微信"), py) > 0);
  assert.ok(score("wei", f("微信"), py) > 0);
  assert.equal(score("qq", f("微信"), py), 0);
});

test("pinyin needs the dictionary; without it Chinese names only match as text", () => {
  assert.equal(score("weixin", f("微信")), 0);
});

test("name matches beat other fields, which beat pinyin of the publisher", () => {
  const exact = score("7-zip", f("7-Zip 24.08"));
  const field = score("7-zip", f("Archiver", ["C:\\Program Files\\7-Zip"]));
  const publisher = score("tx", f("QQ", [], ["腾讯"]), py);
  assert.ok(exact > field && field > publisher && publisher > 0);
});

test("separators and order of letters", () => {
  assert.equal(score("7zip", f("7-Zip")), 1000);
  assert.ok(score("vscode", f("Visual Studio Code")) > 0);
  assert.equal(score("zz", f("abc")), 0);
});

test("several words may come from different fields", () => {
  assert.ok(score("python launcher", f("Python Launcher", ["Python Software Foundation"])) > 0);
  assert.ok(score("adobe 2024", f("Acrobat Reader", ["Adobe", "2024.1"])) > 0);
});

test("rank keeps the best first and ties in their order", () => {
  const items = ["Notepad++", "Microsoft Notepad", "notepad", "Paint"];
  assert.deepEqual(
    rank("notepad", items, (s) => f(s)).map((r) => r.item),
    ["notepad", "Notepad++", "Microsoft Notepad"],
  );
});

test("polyphones read as in names", () => {
  assert.ok(score("cq", f("重庆银行"), py) > 0);
  assert.ok(score("chongqing", f("重庆银行"), py) > 0);
});

test("highlight finds the hit regardless of case", () => {
  assert.deepEqual(highlight("Visual Studio Code", "studio"), ["Visual ", "Studio", " Code"]);
  assert.deepEqual(highlight("abc", "x"), ["abc", "", ""]);
});

test("empty queries match nothing", () => {
  assert.equal(score("  ", f("anything")), 0);
});

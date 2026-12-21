/**
 * Matching for the global search. Pure: no Vue, no backend, so it is tested on its own.
 * Better kinds of match score higher: the whole name, its start, the start of a word in it, anywhere in it,
 * then the other fields (publisher, path, package id, source), then pinyin, then letters in order.
 */

/** Full pinyin and initials of a text with Chinese in it, without tones: 微信 → weixin, wx. */
export type Pinyin = (text: string) => { full: string; initials: string } | null;

export interface Fields {
  /** What the result is called; the best matches are here. */
  name: string;
  /** Publisher, path, package id, source and the like. */
  extra: string[];
  /** Fields whose Chinese is also matched by pinyin (the publisher, say); the name always is. */
  pinyinExtra?: string[];
}

export function normalize(text: string): string {
  return text.normalize("NFKC").toLowerCase().replace(/\s+/g, " ").trim();
}

/** Without the separators people leave out when typing: `7 zip`, `7-zip` and `7zip` are the same. */
const squeeze = (text: string) => text.replace(/[\s\-_.·・()（）[\]【】]+/g, "");
const HAN = /[\u3400-\u9fff\uf900-\ufaff]/;

function inOrder(query: string, text: string): boolean {
  let at = 0;
  for (const ch of query) {
    at = text.indexOf(ch, at);
    if (at < 0) return false;
    at++;
  }
  return true;
}

function pinyinScore(query: string, text: string, pinyin: Pinyin | undefined, base: number): number {
  if (!pinyin || !HAN.test(text) || !/^[a-z]+$/.test(query)) return 0;
  const py = pinyin(text);
  if (!py) return 0;
  if (py.full === query || py.initials === query) return base;
  if (py.full.startsWith(query)) return base - 10;
  if (py.initials.startsWith(query)) return base - 20;
  if (py.full.includes(query)) return base - 150;
  if (query.length >= 2 && py.initials.includes(query)) return base - 170;
  return 0;
}

/** How well `query` matches; 0 is no match. */
export function score(query: string, fields: Fields, pinyin?: Pinyin): number {
  const q = normalize(query);
  if (!q) return 0;
  const name = normalize(fields.name);
  const qs = squeeze(q);
  if (name === q || (qs && squeeze(name) === qs)) return 1000;
  if (name.startsWith(q)) return 900;
  if (name.split(/[\s\-_.·()（）[\]【】/\\]+/).some((word) => word && word.startsWith(q))) return 850;
  const at = name.indexOf(q);
  if (at >= 0) return 800 - Math.min(at, 50);
  if (qs.length > 1 && squeeze(name).includes(qs)) return 760;

  let best = pinyinScore(qs, fields.name, pinyin, 700);
  const extra = fields.extra.map(normalize).filter(Boolean);
  if (extra.some((e) => e === q)) best = Math.max(best, 650);
  else if (extra.some((e) => e.includes(q))) best = Math.max(best, 600);
  // Several words, each found somewhere: `adobe reader`, `python 3.12`.
  const words = q.split(" ").filter(Boolean);
  if (words.length > 1 && words.every((w) => name.includes(w) || extra.some((e) => e.includes(w)))) best = Math.max(best, 560);
  for (const text of fields.pinyinExtra ?? []) best = Math.max(best, pinyinScore(qs, text, pinyin, 450));
  if (best) return best;
  if (qs.length >= 2 && inOrder(qs, squeeze(name))) return 200;
  return 0;
}

/** The part of `text` to emphasise for `query`, as [before, hit, after]; no hit gives [text, "", ""]. */
export function highlight(text: string, query: string): [string, string, string] {
  const q = query.trim().toLowerCase();
  const at = q ? text.toLowerCase().indexOf(q) : -1;
  return at < 0 ? [text, "", ""] : [text.slice(0, at), text.slice(at, at + q.length), text.slice(at + q.length)];
}

/** The entries that match, best first; ties keep the given order. */
export function rank<T>(query: string, items: T[], fieldsOf: (item: T) => Fields, pinyin?: Pinyin, limit = 50): { item: T; score: number }[] {
  const out: { item: T; score: number; i: number }[] = [];
  items.forEach((item, i) => {
    const s = score(query, fieldsOf(item), pinyin);
    if (s > 0) out.push({ item, score: s, i });
  });
  out.sort((a, b) => b.score - a.score || a.i - b.i);
  return out.slice(0, limit).map(({ item, score }) => ({ item, score }));
}

/** Pinyin from pinyin-pro's `pinyin` function, remembered per text. */
export function cachedPinyin(convert: (text: string, options: object) => string[]): Pinyin {
  const memo = new Map<string, { full: string; initials: string }>();
  return (text) => {
    let hit = memo.get(text);
    if (!hit) {
      const han = [...text].filter((c) => HAN.test(c) || /[a-z0-9]/i.test(c)).join("");
      const syllables = convert(han, { toneType: "none", type: "array", nonZh: "consecutive", v: true }).map((s) => s.toLowerCase());
      const parts = syllables.filter((s) => /^[a-z0-9]+$/.test(s));
      hit = { full: parts.join(""), initials: parts.map((s) => s[0]).join("") };
      memo.set(text, hit);
    }
    return hit;
  };
}

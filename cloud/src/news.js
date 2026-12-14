// SPDX-License-Identifier: GPL-3.0-or-later
// "What's new" for the mod's Server Browser (0.20.0). Data only: short text and at most one
// picture per post as raw RGBA of an exact size, so the mod needs no image decoder.
// The same checks run in tools/news.mjs (when a post is written) and here (when it is served).

export const NEWS = {
  maxItems: 5,
  maxTitle: 80,
  maxLine: 140,
  maxLines: 4,
  imageW: 512,
  imageH: 288,
  imageBytes: 512 * 288 * 4,
  // One SQL statement must stay under D1's 100 KB: 32 KiB of picture is 64 KiB of hex.
  partBytes: 32 * 1024,
};

// Control, zero-width and bidi characters never reach a player's screen.
const BAD_CHARS = /[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g;
export const cleanText = (s) => String(s).replace(BAD_CHARS, "").trim();
const chars = (s) => [...s].length;

export const validDate = (s) => typeof s === "string" && /^\d{4}-\d{2}-\d{2}$/.test(s);
export const validImageId = (s) => typeof s === "string" && /^[a-z0-9-]{1,32}$/.test(s);
export const validVersion = (s) => typeof s === "string" && s.length <= 16 && /^\d+(\.\d+){0,3}$/.test(s);

/** A post as stored, or why not. */
export function checkPost({ date, title, lines = [], image = null }) {
  if (!validDate(date)) return { error: "date must be YYYY-MM-DD" };
  const t = cleanText(title ?? "");
  if (!t || chars(t) > NEWS.maxTitle) return { error: `title must be 1 to ${NEWS.maxTitle} characters` };
  if (!Array.isArray(lines) || lines.length > NEWS.maxLines) return { error: `at most ${NEWS.maxLines} lines` };
  const ls = lines.map((l) => cleanText(l)).filter((l) => l);
  if (ls.some((l) => chars(l) > NEWS.maxLine)) return { error: `each line at most ${NEWS.maxLine} characters` };
  if (image !== null && image !== undefined && !validImageId(image)) return { error: "image id: 1 to 32 of a-z, 0-9 and -" };
  return { post: { date, title: t, lines: ls, image: image ?? null } };
}

const headers = (type, maxAge) => ({
  "content-type": type,
  "cache-control": `public, max-age=${maxAge}`,
  "x-content-type-options": "nosniff",
  "content-security-policy": "default-src 'none'; sandbox",
  "cross-origin-resource-policy": "cross-origin",
});

/** Whether every part of picture `id` is there and they add up to exactly one picture. */
async function imageComplete(env, id) {
  const r = await env.DB.prepare(
    "SELECT COUNT(*) AS n, COALESCE(SUM(LENGTH(data)), 0) AS b, COALESCE(MAX(part), -1) AS hi FROM news_image_parts WHERE image_id = ?",
  ).bind(id).first();
  return !!r && r.b === NEWS.imageBytes && r.hi === r.n - 1;
}

/** GET /news: the newest posts (bad rows are left out, never sent half-checked). */
export async function getNews(env) {
  const { results } = await env.DB.prepare(
    "SELECT date, title, lines, image FROM news ORDER BY date DESC, id DESC LIMIT ?",
  ).bind(NEWS.maxItems).all();
  const items = [];
  for (const row of results) {
    let lines;
    try {
      lines = JSON.parse(row.lines);
    } catch {
      continue;
    }
    const { post } = checkPost({ date: row.date, title: row.title, lines, image: row.image });
    if (!post) continue;
    const item = { date: post.date, title: post.title, lines: post.lines };
    if (post.image && (await imageComplete(env, post.image))) item.image = post.image;
    items.push(item);
  }
  const meta = await env.DB.prepare("SELECT v FROM news_meta WHERE k = 'version_latest'").first();
  const version_latest = meta && validVersion(meta.v) ? meta.v : "";
  return new Response(JSON.stringify({ version_latest, items }), { status: 200, headers: headers("application/json", 60) });
}

/** GET /news/image/<id>: exactly 512 x 288 x 4 bytes of RGBA, or 404. */
export async function getNewsImage(env, id) {
  const notFound = () =>
    new Response(JSON.stringify({ error: "no picture" }), { status: 404, headers: { "content-type": "application/json", "cache-control": "no-store" } });
  if (!validImageId(id)) return notFound();
  const { results } = await env.DB.prepare("SELECT part, data FROM news_image_parts WHERE image_id = ? ORDER BY part").bind(id).all();
  const out = new Uint8Array(NEWS.imageBytes);
  let at = 0;
  for (const [i, r] of results.entries()) {
    const bytes = new Uint8Array(r.data);
    if (r.part !== i || at + bytes.length > out.length) return notFound();
    out.set(bytes, at);
    at += bytes.length;
  }
  if (at !== out.length) return notFound();
  return new Response(out, { status: 200, headers: headers("application/octet-stream", 3600) });
}

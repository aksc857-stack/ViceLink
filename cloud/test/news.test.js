import { test } from "node:test";
import assert from "node:assert/strict";
import { deflateSync } from "node:zlib";
import { readFileSync } from "node:fs";
import { handle } from "../src/index.js";
import { NEWS } from "../src/news.js";
import { decodePng, imageSql, latestSql, postSql } from "../tools/news.mjs";
import { makeDb } from "./d1shim.js";

const get = (path) => new Request("https://list.example.workers.dev" + path, { headers: { "cf-connecting-ip": "203.0.113.7" } });

// A real PNG: each row uses a different filter (0-4), so decoding is checked for all five.
function png(w, h, bpp, pixel) {
  const crcTable = Array.from({ length: 256 }, (_, n) => {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    return c >>> 0;
  });
  const crc = (b) => {
    let c = 0xffffffff;
    for (const x of b) c = crcTable[(c ^ x) & 255] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (kind, data) => {
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length);
    const body = Buffer.concat([Buffer.from(kind, "latin1"), data]);
    const c = Buffer.alloc(4);
    c.writeUInt32BE(crc(body));
    return Buffer.concat([len, body, c]);
  };
  const stride = w * bpp;
  const rows = [];
  let prev = Buffer.alloc(stride);
  for (let y = 0; y < h; y++) {
    const cur = Buffer.alloc(stride);
    for (let x = 0; x < w; x++) for (let k = 0; k < bpp; k++) cur[x * bpp + k] = pixel(x, y, k);
    const f = y % 5;
    const out = Buffer.alloc(stride + 1);
    out[0] = f;
    for (let i = 0; i < stride; i++) {
      const a = i >= bpp ? cur[i - bpp] : 0, b = prev[i], c = i >= bpp ? prev[i - bpp] : 0;
      const q = a + b - c, pa = Math.abs(q - a), pb = Math.abs(q - b), pc = Math.abs(q - c);
      const p = [0, a, b, (a + b) >> 1, pa <= pb && pa <= pc ? a : pb <= pc ? b : c][f];
      out[i + 1] = (cur[i] - p) & 255;
    }
    rows.push(out);
    prev = cur;
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr.set([8, bpp === 4 ? 6 : 2, 0, 0, 0], 8);
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk("IHDR", ihdr), chunk("IDAT", deflateSync(Buffer.concat(rows))), chunk("IEND", Buffer.alloc(0))]);
}
const pix = (x, y, k) => (x * 7 + y * 13 + k * 50) & 255;

test("PNG to raw RGBA: every row filter, RGB gets full alpha, other kinds are refused", () => {
  const rgba = decodePng(png(9, 10, 4, pix));
  assert.deepEqual([rgba.w, rgba.h], [9, 10]);
  for (let y = 0; y < 10; y++) for (let x = 0; x < 9; x++) for (let k = 0; k < 4; k++) assert.equal(rgba.rgba[(y * 9 + x) * 4 + k], pix(x, y, k));
  const rgb = decodePng(png(3, 5, 3, pix));
  assert.deepEqual([...rgb.rgba.subarray(0, 8)], [pix(0, 0, 0), pix(0, 0, 1), pix(0, 0, 2), 255, pix(1, 0, 0), pix(1, 0, 1), pix(1, 0, 2), 255]);
  assert.throws(() => decodePng(Buffer.from("GIF89a")), /not a PNG/);
  const gray = png(2, 2, 4, pix);
  gray[8 + 8 + 9] = 0; // color type: grayscale
  assert.throws(() => decodePng(gray), /8-bit RGB or RGBA/);
  assert.throws(() => imageSql(png(10, 10, 4, pix), "a"), /exactly 512 x 288/);
  assert.throws(() => imageSql(png(512, 288, 4, pix), "Bad/Id"), /id:/);
});

test("posts: limits and cleaning on the owner's side", () => {
  assert.throws(() => postSql({ date: "14 Dec", title: "x" }), /YYYY-MM-DD/);
  assert.throws(() => postSql({ date: "2026-12-14", title: "x".repeat(81) }), /title/);
  assert.throws(() => postSql({ date: "2026-12-14", title: "x", lines: ["1", "2", "3", "4", "5"] }), /at most 4/);
  assert.throws(() => postSql({ date: "2026-12-14", title: "x", lines: ["y".repeat(141)] }), /140/);
  assert.throws(() => latestSql("v1; DROP TABLE news"), /version/);
  assert.match(postSql({ date: "2026-12-14", title: "It's \u202enew" }, 5), /'It''s new'/, "quotes escaped, bidi dropped");
});

test("GET /news and the picture: newest five, checked, exact bytes, cache headers", async () => {
  const env = { DB: makeDb() };
  let r = await handle(get("/news"), env);
  assert.equal(r.status, 200);
  assert.deepEqual(await r.json(), { version_latest: "", items: [] });
  assert.equal(r.headers.get("cache-control"), "public, max-age=60");

  const picture = png(512, 288, 3, pix);
  env.DB.raw.exec(imageSql(picture, "menus"));
  env.DB.raw.exec(latestSql("0.21.0"));
  for (let d = 1; d <= 6; d++) env.DB.raw.exec(postSql({ date: `2026-12-0${d}`, title: `Post ${d}`, lines: ["one", "two"] }, d));
  env.DB.raw.exec(postSql({ date: "2026-12-14", title: "New menus", lines: ["Online, Co-op Story, Me"], image: "menus" }, 9));
  env.DB.raw.exec(postSql({ date: "2026-12-13", title: "Missing picture", image: "gone" }, 9));
  // A row written by hand that breaks the rules is left out, not cut.
  env.DB.raw.exec(`INSERT INTO news (date, title, lines, image, created_ms) VALUES ('2026-12-12', 'bad', 'not json', NULL, 1)`);

  r = await handle(get("/news"), env);
  const j = await r.json();
  assert.equal(j.version_latest, "0.21.0");
  assert.deepEqual(j.items.map((i) => i.title), ["New menus", "Missing picture", "Post 6", "Post 5"], "five newest rows, the bad one dropped");
  assert.equal(j.items[0].image, "menus");
  assert.ok(!("image" in j.items[1]), "no picture named when its parts are not all there");
  assert.ok(JSON.stringify(j).length < 16 * 1024, "fits the mod's 16 KiB cap");

  r = await handle(get("/news/image/menus"), env);
  assert.equal(r.status, 200);
  assert.equal(r.headers.get("content-type"), "application/octet-stream");
  assert.equal(r.headers.get("x-content-type-options"), "nosniff");
  const bytes = new Uint8Array(await r.arrayBuffer());
  assert.equal(bytes.length, NEWS.imageBytes);
  assert.deepEqual([...bytes.subarray(0, 4)], [pix(0, 0, 0), pix(0, 0, 1), pix(0, 0, 2), 255]);
  assert.equal(bytes[(287 * 512 + 511) * 4 + 2], pix(511, 287, 2));

  // A picture missing a part, or a bad id, is a 404.
  env.DB.raw.exec("DELETE FROM news_image_parts WHERE image_id = 'menus' AND part = 3");
  assert.equal((await handle(get("/news/image/menus"), env)).status, 404);
  assert.equal((await handle(get("/news/image/..%2Fx"), env)).status, 404);
  assert.ok(!("image" in (await (await handle(get("/news"), env)).json()).items[0]));
});

test("migration: an older database gets the news tables", async () => {
  const mig = readFileSync(new URL("../migrate-0.20.0-news.sql", import.meta.url), "utf8");
  const env = { DB: makeDb("CREATE TABLE servers (server_id TEXT PRIMARY KEY);" + mig) };
  assert.equal((await handle(get("/news"), env)).status, 200);
  assert.equal((await handle(get("/news"), { DB: makeDb("CREATE TABLE servers (server_id TEXT PRIMARY KEY);") })).status, 500, "before the migration: 500, the mod falls back");
});

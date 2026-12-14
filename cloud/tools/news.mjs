#!/usr/bin/env node
// SPDX-License-Identifier: GPL-3.0-or-later
// Writes the SQL for the mod's "What's new" panel; you run it with wrangler (see README.md).
// Nothing here talks to the network. A picture is turned from PNG into raw RGBA here, on your
// PC, so neither the Worker nor the mod ever decodes an image.
//
//   node tools/news.mjs image <picture.png> <id> --out image.sql
//   node tools/news.mjs post --date 2026-12-14 --title "..." [--line "..."]... [--image <id>] --out post.sql
//   node tools/news.mjs latest 0.21.0 --out latest.sql
//
// then: npx wrangler d1 execute vicelink --remote --file=<that file>.sql
// (--out writes UTF-8; PowerShell's `>` may not, so use --out there.)

import { readFileSync, writeFileSync } from "node:fs";
import { inflateSync } from "node:zlib";
import { fileURLToPath } from "node:url";
import { NEWS, checkPost, validImageId, validVersion } from "../src/news.js";

const sqlText = (s) => `'${String(s).replace(/'/g, "''")}'`;

/** 8-bit RGB or RGBA, non-interlaced PNG -> { w, h, rgba }. Anything else is refused. */
export function decodePng(buf) {
  const sig = [137, 80, 78, 71, 13, 10, 26, 10];
  if (buf.length < 8 || sig.some((b, i) => buf[i] !== b)) throw new Error("not a PNG file");
  let at = 8, w = 0, h = 0, type = -1;
  const idat = [];
  while (at + 8 <= buf.length) {
    const len = buf.readUInt32BE(at);
    const kind = buf.toString("latin1", at + 4, at + 8);
    const data = buf.subarray(at + 8, at + 8 + len);
    if (data.length !== len) throw new Error("PNG is cut short");
    if (kind === "IHDR") {
      w = data.readUInt32BE(0);
      h = data.readUInt32BE(4);
      const [depth, ctype, , , interlace] = data.subarray(8, 13);
      if (depth !== 8 || (ctype !== 2 && ctype !== 6) || interlace !== 0) {
        throw new Error("use an 8-bit RGB or RGBA PNG without interlacing (re-save it from any image editor)");
      }
      type = ctype;
    } else if (kind === "IDAT") idat.push(data);
    else if (kind === "IEND") break;
    at += 12 + len;
  }
  if (type < 0) throw new Error("PNG has no header");
  const bpp = type === 6 ? 4 : 3;
  const stride = w * bpp;
  const raw = inflateSync(Buffer.concat(idat));
  if (raw.length !== (stride + 1) * h) throw new Error("PNG data has the wrong size");
  const px = Buffer.alloc(stride * h);
  for (let y = 0; y < h; y++) {
    const f = raw[y * (stride + 1)];
    const src = raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1));
    const row = px.subarray(y * stride, (y + 1) * stride);
    const up = y > 0 ? px.subarray((y - 1) * stride, y * stride) : null;
    for (let i = 0; i < stride; i++) {
      const a = i >= bpp ? row[i - bpp] : 0;
      const b = up ? up[i] : 0;
      const c = up && i >= bpp ? up[i - bpp] : 0;
      let p;
      switch (f) {
        case 0: p = 0; break;
        case 1: p = a; break;
        case 2: p = b; break;
        case 3: p = (a + b) >> 1; break;
        case 4: {
          const q = a + b - c, pa = Math.abs(q - a), pb = Math.abs(q - b), pc = Math.abs(q - c);
          p = pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
          break;
        }
        default: throw new Error(`PNG row filter ${f} is not valid`);
      }
      row[i] = (src[i] + p) & 255;
    }
  }
  if (bpp === 4) return { w, h, rgba: px };
  const rgba = Buffer.alloc(w * h * 4);
  for (let i = 0, j = 0; i < px.length; i += 3, j += 4) {
    rgba[j] = px[i]; rgba[j + 1] = px[i + 1]; rgba[j + 2] = px[i + 2]; rgba[j + 3] = 255;
  }
  return { w, h, rgba };
}

/** SQL that stores (or replaces) picture `id` from PNG bytes. */
export function imageSql(png, id) {
  if (!validImageId(id)) throw new Error("id: 1 to 32 of a-z, 0-9 and -");
  const { w, h, rgba } = decodePng(png);
  if (w !== NEWS.imageW || h !== NEWS.imageH) throw new Error(`the picture must be exactly ${NEWS.imageW} x ${NEWS.imageH} (it is ${w} x ${h})`);
  const out = [`DELETE FROM news_image_parts WHERE image_id = ${sqlText(id)};`];
  for (let part = 0; part * NEWS.partBytes < rgba.length; part++) {
    const hex = rgba.subarray(part * NEWS.partBytes, (part + 1) * NEWS.partBytes).toString("hex");
    out.push(`INSERT INTO news_image_parts (image_id, part, data) VALUES (${sqlText(id)}, ${part}, X'${hex}');`);
  }
  return out.join("\n") + "\n";
}

/** SQL that adds one post. */
export function postSql(p, nowMs = Date.now()) {
  const { post, error } = checkPost(p);
  if (error) throw new Error(error);
  const image = post.image ? sqlText(post.image) : "NULL";
  return `INSERT INTO news (date, title, lines, image, created_ms) VALUES (${sqlText(post.date)}, ${sqlText(post.title)}, ${sqlText(JSON.stringify(post.lines))}, ${image}, ${nowMs});\n`;
}

/** SQL that sets the newest Vice Link version the panel names. */
export function latestSql(v) {
  if (!validVersion(v)) throw new Error("version like 0.21.0");
  return `INSERT INTO news_meta (k, v) VALUES ('version_latest', ${sqlText(v)}) ON CONFLICT(k) DO UPDATE SET v = excluded.v;\n`;
}

function main(argv) {
  const [cmd, ...rest] = argv;
  if (cmd === "image" && rest.length === 2) return imageSql(readFileSync(rest[0]), rest[1]);
  if (cmd === "latest" && rest.length === 1) return latestSql(rest[0]);
  if (cmd === "post") {
    const p = { lines: [] };
    for (let i = 0; i < rest.length; i += 2) {
      const [k, v] = [rest[i], rest[i + 1]];
      if (v === undefined) throw new Error(`${k} needs a value`);
      if (k === "--date") p.date = v;
      else if (k === "--title") p.title = v;
      else if (k === "--line") p.lines.push(v);
      else if (k === "--image") p.image = v;
      else throw new Error(`unknown option ${k}`);
    }
    return postSql(p);
  }
  throw new Error("usage: news.mjs image <file.png> <id> | post --date YYYY-MM-DD --title T [--line L]... [--image id] | latest <version>  (add --out <file.sql>)");
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  try {
    const args = process.argv.slice(2);
    const o = args.indexOf("--out");
    const out = o >= 0 ? args.splice(o, 2)[1] : null;
    if (o >= 0 && !out) throw new Error("--out needs a file name");
    const sql = main(args);
    if (out) {
      writeFileSync(out, sql, "utf8");
      process.stderr.write(`wrote ${out}: now run  npx wrangler d1 execute vicelink --remote --file=${out}\n`);
    } else process.stdout.write(sql);
  } catch (e) {
    process.stderr.write(`news.mjs: ${e.message}\n`);
    process.exit(1);
  }
}

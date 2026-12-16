# SPDX-License-Identifier: GPL-3.0-or-later
"""Builds the Cairo faces the mod bakes (crates/vicelink-mp-ui/assets/fonts/).

Cairo (SIL OFL 1.1, no Reserved Font Name) ships as a variable font whose joined Arabic
letters live only behind OpenType GSUB. The mod's GDI baker draws Unicode presentation
forms (U+FB50..U+FEFC), so this script:
  1. makes static instances (wght 700 and 800, slnt 0);
  2. adds cmap entries for every presentation form, pointing at the glyph Cairo's own
     init/medi/fina/isol (and rlig/liga for lam-alef) features produce;
  3. widens the space to 0.27 em (Cairo's 0.218 em rounds to 2 px at small sizes, so words ran
     together in game);
  4. renames the family to "VL Cairo" / "VL Cairo ExtraBold" so an installed Cairo can
     never be picked instead.
Needs fontTools. Usage: python make_vl_cairo.py Cairo-VF.ttf OUTDIR
"""
import sys, unicodedata
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

FORM_FEAT = {'isolated': 'isol', 'final': 'fina', 'initial': 'init', 'medial': 'medi'}


def lookups_for(font, tag):
    gsub = font['GSUB'].table
    idx = set()
    for sr in gsub.ScriptList.ScriptRecord:
        if sr.ScriptTag != 'arab':
            continue
        langs = [sr.Script.DefaultLangSys] + [l.LangSys for l in sr.Script.LangSysRecord]
        for ls in langs:
            if ls is None:
                continue
            for fi in ls.FeatureIndex:
                fr = gsub.FeatureList.FeatureRecord[fi]
                if fr.FeatureTag == tag:
                    idx.update(fr.Feature.LookupListIndex)
    out = []
    for i in sorted(idx):
        lk = gsub.LookupList.Lookup[i]
        for st in lk.SubTable:
            if lk.LookupType == 7:
                out.append((st.ExtSubTable.LookupType, st.ExtSubTable))
            else:
                out.append((lk.LookupType, st))
    return out


def single(font, tag, glyph):
    for t, st in lookups_for(font, tag):
        if t == 1 and glyph in st.mapping:
            return st.mapping[glyph]
    return None


def ligature(font, tags, first, second):
    for tag in tags:
        for t, st in lookups_for(font, tag):
            if t != 4:
                continue
            for lig in st.ligatures.get(first, []):
                if lig.Component == [second]:
                    return lig.LigGlyph
    return None


def build(src, out_dir, wght, family, style_name):
    f = instancer.instantiateVariableFont(TTFont(src), {'wght': wght, 'slnt': 0}, updateFontNames=True)
    cmap = f.getBestCmap()
    add, missing = {}, []
    for cp in list(range(0xFB50, 0xFE00)) + list(range(0xFE70, 0xFEFD)):
        if cp in cmap:
            continue
        try:
            dec = unicodedata.decomposition(chr(cp))
        except ValueError:
            continue
        if not dec.startswith('<'):
            continue
        tag, *bases = dec.split()
        form = FORM_FEAT.get(tag.strip('<>'))
        bases = [int(b, 16) for b in bases]
        if form is None or any(b not in cmap for b in bases if b != 0x20):
            continue
        g = None
        if len(bases) == 1:
            base = cmap[bases[0]]
            g = base if form == 'isol' and single(font=f, tag='isol', glyph=base) is None else single(f, form, base)
        elif len(bases) == 2 and bases[0] == 0x20:  # isolated harakat: the mark itself
            g = cmap.get(bases[1])
        elif len(bases) == 2 and bases[0] == 0x644:  # lam-alef
            lam = single(f, 'init' if form == 'isol' else 'medi', cmap[0x644]) or cmap[0x644]
            alef = single(f, 'fina', cmap[bases[1]]) or cmap[bases[1]]
            g = ligature(f, ('rlig', 'liga', 'calt'), lam, alef)
        if g is None:
            if len(bases) == 1 or (bases[0] == 0x644 and bases[1] in (0x622, 0x623, 0x625, 0x627)):
                missing.append(hex(cp))
            continue
        add[cp] = g
    for t in f['cmap'].tables:
        if t.isUnicode():
            t.cmap.update(add)
    hmtx = f['hmtx']
    for cp in (0x20, 0xA0):
        g = cmap.get(cp)
        if g is not None:
            adv, lsb = hmtx[g]
            hmtx[g] = (max(adv, 270), lsb)
    name = f['name']
    for rec in list(name.names):
        if rec.nameID in (1, 4, 16, 17, 6, 3):
            name.removeNames(nameID=rec.nameID)
    name.setName(family, 1, 3, 1, 0x409)
    name.setName(style_name, 2, 3, 1, 0x409)
    full = family if style_name == 'Regular' else f'{family} {style_name}'
    name.setName(full, 4, 3, 1, 0x409)
    name.setName(full.replace(' ', '-'), 6, 3, 1, 0x409)
    name.setName(f'{full};ViceLink', 3, 3, 1, 0x409)
    out = f"{out_dir}/{full.replace(' ', '')}.ttf"
    f.save(out)
    print(out, 'added', len(add), 'missing', missing)
    return missing


if __name__ == '__main__':
    src, out_dir = sys.argv[1], sys.argv[2]
    m1 = build(src, out_dir, 700, 'VL Cairo', 'Bold')
    m2 = build(src, out_dir, 800, 'VL Cairo ExtraBold', 'Regular')
    sys.exit(1 if (m1 or m2) else 0)

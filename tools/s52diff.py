#!/usr/bin/env python3
"""Diff manx's S-52 instruction stream against OpenCPN's (tools/s52oracle).

    manx --dump-ir <charts> /tmp/run
    tools/s52oracle/build/s52oracle --plib assets/s52/chartsymbols.xml \
        < /tmp/run.features.ndjson > /tmp/run.oracle.ndjson
    tools/s52diff.py /tmp/run.manx.ndjson /tmp/run.oracle.ndjson

Records are joined on `id`. Every divergence is bucketed by kind and object
class so the output ranks *what to fix next*, not just what differs.
"""

import json
import re
import sys
from collections import Counter, defaultdict

TOKEN_RE = re.compile(r"^([A-Z]{2})\((.*)\)$")


def parse_token(tok):
    """'LS(SOLD,1,CSTLN)' -> ('LS', ['SOLD','1','CSTLN']); unparsable -> (tok, [])."""
    m = TOKEN_RE.match(tok.strip().rstrip("\x1f"))
    if not m:
        return (tok.strip().rstrip("\x1f"), [])
    op, argstr = m.group(1), m.group(2)
    # chartsymbols.xml has rows with a stray extra ')' (LNDARE's TX); the greedy
    # regex leaves it inside the last argument. Drop unbalanced trailing parens
    # so this does not read as a value mismatch.
    while argstr.endswith(")") and argstr.count(")") > argstr.count("("):
        argstr = argstr[:-1]
    args, cur, depth, quoted = [], "", 0, False
    for c in argstr:
        if c == "'":
            quoted = not quoted
            continue
        if c == "," and not quoted and depth == 0:
            args.append(cur.strip())
            cur = ""
        else:
            if c == "(":
                depth += 1
            elif c == ")":
                depth -= 1
            cur += c
    args.append(cur.strip())
    return (op, args)


SOUND_GLYPH_RE = re.compile(r"^SY\(SOUND[GS][A-Z0-9]{2}\)$")


def normalise(toks, side, deviations):
    """Fold away differences manx makes on purpose, counting each one.

    These are architectural choices, not bugs, and they are numerous enough
    that leaving them in the ranking would bury everything else. Each fold is
    reported separately so it stays visible.
    """
    out = []
    i = 0
    while i < len(toks):
        t = toks[i]

        # OpenCPN emits MP() for a multipoint sounding and expands it per point
        # inside the renderer; manx has a dedicated multipoint path and
        # returns nothing from the CS procedure.
        if side == "opencpn" and t == "MP()":
            deviations["multipoint sounding expanded by the renderer, not CS"] += 1
            i += 1
            continue

        # manx draws soundings as text wherever they appear; OpenCPN
        # composes them from per-digit symbols (SY(SOUNDG21);SY(SOUNDG12)).
        # Which digits, and in which set, main() compares.
        if side == "opencpn" and SOUND_GLYPH_RE.match(t):
            while i < len(toks) and SOUND_GLYPH_RE.match(toks[i]):
                i += 1
            out.append("SOUNDING()")
            continue
        if side == "manx" and t.replace("'", "").startswith("TE(%4.1lf,VALSOU"):
            out.append("SOUNDING()")
            i += 1
            continue

        # manx builds light descriptions and sector arcs in the tile builder
        # (litdsn01 / light_sector_info) instead of returning them from the CS
        # procedure, so its IR carries only the bare symbol. The two are
        # compared by light_problems() instead.
        # LITDSN01's output is a quoted *literal* in display group 23; every
        # other TX names an attribute. That tells the two apart without
        # enumerating light-character abbreviations.
        if side == "opencpn" and t.startswith("TX('") and t.rstrip(")").endswith(",23"):
            i += 1
            continue
        if side == "opencpn" and t.startswith("CA("):
            i += 1
            continue

        out.append(t)
        i += 1
    return out


def norm_num(s):
    """Compare 2 and 2.0 and 2.00 as equal; leave non-numerics alone."""
    try:
        f = float(s)
        return f"{f:g}"
    except (ValueError, TypeError):
        return s


def args_differ(a, b):
    """Return the index of the first differing arg, or None. '?' is manx's
    marker for a field it does not model — reported separately, not as a value
    mismatch."""
    n = max(len(a), len(b))
    for i in range(n):
        x = a[i] if i < len(a) else "<missing>"
        y = b[i] if i < len(b) else "<missing>"
        if x == "?" or y == "?":
            continue
        if norm_num(x) != norm_num(y):
            return i
    return None


def light_texts(ora):
    """The description OpenCPN has for each light. It writes none where the
    light before it, at the same place, reads the same; the oracle gives no
    positions, so to it every light stands at one place."""
    out, last = {}, ""
    for fid, r in ora.items():
        if r["obj"] == "LIGHTS":
            for t in r["expanded"]:
                if t.startswith("TX('") and t.rstrip(")").endswith(",23"):
                    last = t[4:t.index("'", 4)]
            out[fid] = last
    return out


def light_problems(nrec, orec, text, deviations):
    """What each engine writes beside a light, and the arc it draws."""
    arc = None
    for t in orec["expanded"]:
        if t.startswith("CA("):
            a = [x.strip() for x in t[3:].split(",")]
            arc = [a[2], float(a[4]) % 360, float(a[5]) % 360, float(a[6])]
    ntext, narc = nrec.get("light_text"), nrec.get("light_arc")
    if (ntext or "").strip() != (text or "").strip():
        yield "light_text", f"manx={ntext!r} opencpn={text!r}"
    if narc:
        color, s1, s2, radius, faint = narc
        full = (s1, s2) == (0, 360)
        if not full and (s2 - s1) % 360 < 1:
            deviations["sector under a degree (an all-round light in OpenCPN)"] += 1
            return
        # Charted as seen from the sea, drawn as seen from the light.
        turn = 0 if full else 180
        narc = ["CHBRN" if faint else color, (s1 + turn) % 360, (s2 + turn) % 360, radius]
        if arc:  # OpenCPN prints a tenth of a degree
            narc[1:3] = [b if abs(a - b) < 0.051 else a for a, b in zip(narc[1:3], arc[1:3])]
    if narc != arc:
        yield "light_arc", f"manx={narc} opencpn={arc}"


def load(path):
    out = {}
    with open(path) as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            rec = json.loads(line)
            out[rec["id"]] = rec
    return out


def main():
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    nav = load(sys.argv[1])
    ora = load(sys.argv[2])
    verbose = "-v" in sys.argv
    feats = {}
    if "--features" in sys.argv:
        feats = load(sys.argv[sys.argv.index("--features") + 1])

    def arg(name, default):
        return float(sys.argv[sys.argv.index(name) + 1]) if name in sys.argv else default

    safety_contour = arg("--safety-contour", 3.0)
    deep_contour = arg("--deep-contour", 6.0)
    # Each chart's safety contour as Manx selects it: the shallowest DEPCNT
    # line at least as deep as the setting (src/s52/engine.rs).
    chart_safety = {}
    for fid, f in feats.items():
        v = f.get("attrs", {}).get("VALDCO")
        if f.get("obj") == "DEPCNT" and v and v[1] is not None and v[1] >= safety_contour:
            chart = fid.split("#")[0]
            chart_safety[chart] = min(v[1], chart_safety.get(chart, v[1]))

    def kept_contour(fid):
        f = feats.get(fid, {})
        v = f.get("attrs", {}).get("VALDCO")
        sel = chart_safety.get(fid.split("#")[0])
        return f.get("obj") == "DEPCNT" and v and sel is not None and sel > deep_contour and abs(v[1] - sel) < 1e-4

    kinds = Counter()
    by_class = defaultdict(Counter)
    examples = defaultdict(list)
    unmodeled = Counter()
    deviations = Counter()
    n = 0

    texts = light_texts(ora)
    kinds["no answer from Manx"] += len(ora.keys() - nav.keys())
    for fid, nrec in sorted(nav.items()):
        orec = ora.get(fid)
        if orec is None:
            kinds["no answer from OpenCPN"] += 1
            continue
        n += 1
        cls = nrec["obj"]
        nlup, olup = nrec.get("lup"), orec.get("lup")

        # CS procedures whose OpenCPN result depends on chart context the oracle
        # is not given (associated depth areas, floating/rigid ATON arrays).
        # Divergences involving these are suffixed [ctx] — they are suspect, not
        # proof of a manx bug.
        # Once manx ships the surrounding depth areas with a feature
        # ("assoc_used"), the oracle runs UDWHAZ03 over the same neighbourhood
        # and the result is decidable — no caveat needed.
        ctx_sensitive = not orec.get("assoc_used") and bool(
            set(orec.get("cs", [])) & {"OBSTRN04", "WRECKS02", "TOPMAR01", "DEPVAL01", "UDWHAZ03"}
        )

        def note(kind, detail):
            if ctx_sensitive and kind.startswith("expand"):
                kind += " [ctx]"
            kinds[kind] += 1
            by_class[kind][cls] += 1
            if len(examples[(kind, cls)]) < 3:
                examples[(kind, cls)].append((fid, detail))

        # A table mismatch means the two engines were configured differently
        # (simplified vs paper points, plain vs symbolized boundaries). Every
        # downstream divergence would then be meaningless, so call it out first.
        if nlup and olup:
            ntab = nlup.get("tnam", "").upper().replace("_BOUNDARIES", "").replace("_CHART", "")
            otab = olup.get("tnam", "").upper().replace("_BOUNDARIES", "").replace("_CHART", "")
            if ntab != otab:
                note("SETTINGS_MISMATCH_table", f"manx={nlup.get('tnam')} opencpn={olup.get('tnam')}")

        if (nlup is None) != (olup is None):
            note("lup_missing", f"manx={'None' if nlup is None else 'ok'} "
                               f"opencpn={'None' if olup is None else 'ok'}")
            continue
        if nlup is None:
            continue

        # --- LUP selection: same instruction string means the same LUP row ---
        ninst = nlup["inst"].replace("\x1f", "").strip()
        oinst = olup["inst"].replace("\x1f", "").strip()
        if ninst != oinst:
            note("lup_selection", f"manx={ninst!r} opencpn={oinst!r}")
        if nlup["dpri"] != olup["dpri"]:
            note("lup_priority", f"manx={nlup['dpri']} opencpn={olup['dpri']}")
        ndisc = nlup["disc"].upper()
        odisc = olup["disc"].upper()
        if ndisc[:4] != odisc[:4]:
            note("lup_category", f"manx={ndisc} opencpn={odisc}")

        # --- visibility: would the feature be drawn at all? ---
        # A third decision layer, independent of symbology: display category,
        # SCAMIN and SUPER_SCAMIN. A feature can resolve to exactly the right
        # instructions and still never reach the screen.
        nvis = (nrec.get("visibility") or {}).get("visible")
        ovis = orec.get("visible")
        # The safety contour Manx keeps where OpenCPN drops it (below) is shown
        # at every scale, like any other safety contour.
        kept = kept_contour(fid)
        if nvis is not None and ovis is not None and nvis != ovis and not (kept and nvis):
            v = nrec["visibility"]
            why = "scale" if not v.get("scale_ok") else "category"
            note(
                "visibility",
                f"manx={'shown' if nvis else 'hidden (' + why + ')'} "
                f"opencpn={'shown' if ovis else 'hidden'}",
            )

        glyphs = [t.strip()[3:-1] for t in orec["expanded"] if SOUND_GLYPH_RE.match(t.strip())]
        ours = nrec.get("sounding") or []
        # OpenCPN adds 0.01 to every depth against rounding, so to it a whole
        # number from 10 to 30 has a fraction, and room is left for its digit.
        spaced = lambda g: [x[:6] + {"2": "1", "1": "0"}.get(x[6], "?") + x[7:] if x[6].isdigit() else x for x in g]
        if glyphs != ours and glyphs and spaced(glyphs) == ours:
            deviations["whole depth drawn half a digit left (OpenCPN's rounding allowance)"] += 1
        elif glyphs and glyphs != ours:
            note("sounding", f"manx={nrec.get('sounding')} opencpn={glyphs}")

        if cls == "LIGHTS":
            for kind, detail in light_problems(nrec, orec, texts[fid], deviations):
                note(kind, detail)

        # --- expanded instruction stream ---
        # OP(...) is a priority override that some CS procedures emit, but
        # OpenCPN's StringToRules has no "OP" instruction: it scans straight
        # past the token and the override never reaches its renderer. Dropping
        # it here compares what each engine actually draws.
        # OpenCPN's DEPARE01 leaves `drval2` uninitialised when the feature has
        # no DRVAL2 (s52cnsy.cpp:621-631 — the intended `drval2 = drval1 + 0.01`
        # is commented out), so its depth shade comes from whatever was on the
        # stack. Every AC divergence in the corpus is a feature with no DRVAL2
        # and none with one, so manx's reading is the correct one and the
        # oracle's answer here is not evidence.
        if cls in ("DEPARE", "DRGARE") and fid in feats:
            if "DRVAL2" not in feats[fid].get("attrs", {}):
                deviations["DEPARE01 depth shade (OpenCPN reads uninitialised DRVAL2)"] += 1
                orec = dict(orec)
                orec["expanded"] = [
                    t for t in orec["expanded"] if not t.startswith("AC(")
                ]
                nrec = dict(nrec)
                nrec["expanded"] = [
                    t for t in nrec["expanded"] if not t.startswith("AC(")
                ]

        # OpenCPN's SetSafetyContour drops the safety contour altogether when
        # the chart's next line is deeper than the deep contour; S-52 asks for
        # the next deeper contour, and Manx keeps it (src/s52/engine.rs,
        # chart_safety_contour). Fold out exactly those lines.
        if cls == "DEPCNT" and fid in feats:
            if kept:
                deviations["safety contour deeper than the deep contour (kept by Manx, dropped by OpenCPN)"] += 1
                nrec = dict(nrec)
                orec = dict(orec)
                nrec["expanded"] = [t for t in nrec["expanded"] if not t.startswith("LS(")]
                orec["expanded"] = [t for t in orec["expanded"] if not t.startswith("LS(")]

        nraw = [t.strip() for t in nrec["expanded"] if not t.startswith("OP(")]
        oraw = [t.strip() for t in orec["expanded"] if not t.startswith("OP(")]

        # OpenCPN draws nothing for a wreck that lacks CATWRK or WATLEV; Manx
        # draws the plain wreck symbol (src/s52/cs/wrecks.rs).
        attrs = feats[fid].get("attrs", {}) if fid in feats else {}
        if cls == "WRECKS" and fid in feats and not {"CATWRK", "WATLEV"} <= set(attrs):
            if "VALSOU" not in attrs and nraw[:1] in (["SY(WRECKS05)"], ["SY(WRECKS01)"]) and oraw == nraw[1:]:
                deviations["wreck without category or water level (not drawn by OpenCPN)"] += 1
                nraw = nraw[1:]

        # OpenCPN's LIGHTS06 declares `orientstr` and leaves the assignment
        # commented out, so every directional light comes out as a question
        # mark whatever its ORIENT. manx draws the oriented flare the S-52
        # procedure describes; drop both sides of that substitution.
        if "SY(QUESMRK1)" in oraw:
            deviations["directional light (OpenCPN's ORIENT handling is disabled)"] += 1
            oraw = [t for t in oraw if t != "SY(QUESMRK1)"]
            for k, t in enumerate(nraw):
                if t.startswith("SY("):
                    nraw.pop(k)
                    break
        ntok = [parse_token(t) for t in normalise(nraw, "manx", deviations)]
        otok = [parse_token(t) for t in normalise(oraw, "opencpn", deviations)]
        if len(ntok) != len(otok):
            def show(toks):
                return [op + "(" + ",".join(args) + ")" for op, args in toks]
            note("expand_count", f"manx={show(ntok)} opencpn={show(otok)}")
        else:
            for i, ((nop, nargs), (oop, oargs)) in enumerate(zip(ntok, otok)):
                if nop != oop:
                    note("expand_opcode",
                         f"#{i} manx={nrec['expanded'][i].strip()!r} "
                         f"opencpn={orec['expanded'][i].strip()!r}")
                    break
                j = args_differ(nargs, oargs)
                if j is not None:
                    note(f"expand_args_{nop}",
                         f"#{i} arg{j} manx={nrec['expanded'][i].strip()!r} "
                         f"opencpn={orec['expanded'][i].strip()!r}")
                    break
                # manx modelled fewer args than OpenCPN emitted
                if len(nargs) < len(oargs):
                    unmodeled[f"{nop}:arg{len(nargs)}..{len(oargs)-1}"] += 1
                for k, a in enumerate(nargs):
                    if a == "?":
                        unmodeled[f"{nop}:arg{k}"] += 1

    print(f"compared {n} features\n")
    total_bad = sum(kinds.values())
    print(f"{total_bad} features with at least one divergence "
          f"({100.0*total_bad/max(n,1):.1f}%)\n")

    print("divergence by kind:")
    for kind, cnt in (+kinds).most_common():
        print(f"  {cnt:7d}  {kind}")
        for cls, c in by_class[kind].most_common(8):
            print(f"           {c:6d}  {cls}")
            if verbose:
                for fid, detail in examples[(kind, cls)]:
                    print(f"                    id={fid} {detail}")
    if deviations:
        print("\nknown deviations folded out (manx renders these elsewhere):")
        for k, c in deviations.most_common():
            print(f"  {c:7d}  {k}")
    if unmodeled:
        print("\nfields OpenCPN emits that manx does not model:")
        for k, c in unmodeled.most_common(15):
            print(f"  {c:7d}  {k}")
    # Every known deviation has been folded out above, so anything left is a
    # divergence nobody has explained: that is a failure, not a statistic.
    if n == 0:
        print("\nFAIL: nothing was compared")
        return 1
    if total_bad:
        print(f"\nFAIL: {total_bad} features diverge from OpenCPN without a known reason")
        return 1
    print("\nPASS: no unexplained divergence")
    return 0


if __name__ == "__main__":
    sys.exit(main())

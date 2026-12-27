# Testing the S-101 drawing

Free charts (S-57, `.000`) can be drawn by the rules and symbols of the
International Hydrographic Organization (IHO) in place of the S-52 engine that
follows OpenCPN. The o-charts always use the S-52 engine: their licence is for
software derived from OpenCPN.

In a downloaded test build, open a terminal in its folder (on Windows, Git Bash):

1. `bash tools/fetch_s101.sh` downloads the IHO files into `s101/iho`.
2. Start Manx and tick **Free charts by the new S-101 rules (test)** in the
   Display window. `MANX_S101=1` does the same for one run.

The IHO files have no licence that lets us pass them on. They are not in this
repository, and must not go into a release before the IHO agrees.

| Where | What |
|---|---|
| `s101/` | The engine. Knows nothing of Manx or OpenCPN. Follows tile57 (MIT, see `s101/NOTICE`). |
| `src/iho.rs` | Gives it a chart and Manx's settings, and keeps the answer. |
| `src/tiles/builder/iho.rs` | Puts the answer into a tile. |

Checks that need the IHO files:

```sh
cargo test -p s101 -- --include-ignored
cargo test --lib iho:: -- --include-ignored
MANX_S101=1 manx --dump-ir CHARTS OUT    # adds "s101" to each object
```

Manx differs from the IHO's rules on purpose in this:

- Depths of dangers, contours and dredged areas are Manx's own text, in the
  mariner's unit. The IHO's digits are always metres.
- A dredged area names its depth and year, and only where that fits inside it.
- "by" and "bn" before the names of buoys and beacons are left out.
- Objects out of their season are not drawn. When the clock is plainly wrong
  all are.
- Light sectors are half the size, as in the S-52 engine, and so is the line of a
  directional light: the IHO's goes as far as the light.
- A restriction (`RESTRN`) that the catalogue does not foresee for an area is
  shown there all the same.
- The shallow water pattern and the marks for "more information" and "has a
  date" are off, as S-52 has them until asked for.

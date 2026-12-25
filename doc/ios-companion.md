# The iPhone and iPad companion

The design, being built (see Steps). Written 2026-12-23.

**In one line:** Manx on the boat's Raspberry Pi decrypts and prepares the
chart; the app draws it on its own graphics chip, so it moves like any native
app.

```
 boat's Pi (GPL)                                iPhone / iPad (not GPL)
 oexserverd ─► Manx: charts, S-52, routing,     app: draws chart tiles, boat,
               alarms, logbook, Signal K        AIS and route; buttons, alarms
                    │
                    └── "Share with iPad" ◄── Wi-Fi, TLS WebSocket ──►┘
```

## Why this shape

| Way | Verdict |
|---|---|
| Port Manx to iOS | No: `oexserverd` does not exist for iOS, and the GPL and the App Store do not mix |
| VNC, video of the Pi's screen | No: every movement waits for the Wi-Fi |
| A picture per view, or picture tiles | No: blurred after every pinch until the next picture comes |
| **Ready-to-draw tiles, drawn on the iPad** | **Chosen**: only new detail waits for the Wi-Fi, moving never does |

Manx already works this way inside: a worker cuts the chart into tiles of
triangles, lines, symbol positions and texts, with the S-52 decisions made
(`TilePacket`), and the graphics chip only draws them. The Pi sends those
tiles. The app keeps the ones round the view in memory, and asks for the
neighbours and the next zoom before they are wanted. Night colours, turning
the chart and pinching need nothing from the Pi.

Measured on one core of a PC, NOAA charts of Boston, a full iPad Pro screen
(2732 × 2048) never seen before:

| View | Tiles | Sent, packed | Built in | Server memory |
|---|---|---|---|---|
| Harbour, 2.5 m/pixel | 120 | 555 KB | 0.33 s | 56 MB |
| Bay, 8 m/pixel | 70 | 377 KB | 0.18 s | 63 MB |
| Coast, 40 m/pixel | 130 | 388 KB | 0.20 s | 65 MB |

One tile takes about 2 ms, so a screen starts to fill at once. A pan needs
only its edge.

## The two programs

**On the Pi: Manx itself**, with a switch "Share with iPad". No separate
server app: the charts are already open there. The same program started as
`manx --serve` opens no window and never touches the graphics chip; that is the
server-only version for a Pi Zero 2 W. One program, one update, one
place for bugs. `tungstenite` serves WebSockets as well as it calls them, and
`rustls` is already in. Only making the Pi's own key needs a small new
library (`rcgen`), to be approved then.

**On the iPad: Manx's own screen**, not a copy of it. Windows, buttons,
instruments and colours are drawn by the same source files (`ui*.rs`), so
they are the same to the pixel, and a change in Manx is a change on the iPad.
egui, wgpu and winit all run on iOS.

```
 manx-ui      windows, panels, chart drawing          MPL 2.0, used by both
 Manx         manx-ui + charts, S-52, routing, server       GPL
 the app      manx-ui + connection to the Pi                MPL 2.0
```

Inside, Manx becomes two halves: a **Core** (charts, routes, alarms, Signal K,
logbook, weather, shop) and a **Screen** (camera, drawing, windows). Manx is
both, `--serve` is the Core alone, the app is the Screen alone. Places on the
chart travel as latitude and longitude; the Screen projects them, so they move
with the chart. The app also builds for Linux, which is how it is tested.

Safety, boat, units and chart detail belong to the boat and are shared. The
palette, the interface size, chart-up, follow and the instrument layout belong
to each screen.

### On an iPhone

The same windows and buttons, laid out for a narrow screen, in Manx itself:

- The chart comes first. One row at the bottom, under the thumb: MOB, Where
  to?, Weather, Anchor, More. More opens a sheet with the rest and the
  day/night colours, and closes once one is chosen. (Built: `ui::phone`.)
- Always there, never folded away: MOB, a ringing alarm, a lost link.
- The instruments are one low row, beside the buttons when held sideways.
- No zoom buttons: a phone is pinched.
- Windows are sheets of the full width, one at a time.
- Nothing under 44 points, nothing under the notch or the home bar.

### What goes over the wire

One documented WebSocket: JSON for facts, a simple binary format for tiles.

| App → Pi | Pi → app |
|---|---|
| the view, and the tiles it lacks | those tiles; symbols, patterns and colours once, at the start |
| "what is here?" at a position | the same answer as the chart query in Manx |
| man overboard, silence, anchor | boat, AIS, alarms, twice a second |
| go to, follow, stop | route, guidance, ETA |

The Pi does all the thinking: one route, one alarm list, one logbook, whoever
pressed the button.

## Licence

- **GPL:** two programs that talk over a documented network protocol are
  separate works, which is how the FSF's GPL FAQ sees sockets. The format is
  plain: shapes, colours, positions, texts. Manx on the Pi stays GPL, server
  part included.
- **`manx-ui` and the app: MPL 2.0.** The App Store accepts it (Firefox and VLC
  for iOS use it), it combines with the GPL (its section 3.3), changes to
  these files stay open, and contributors need sign nothing. Each file says so
  in its header.
- **Only what is ours may move there.** The git history shows no outside
  contributors, and the `ui*.rs` files mention OpenCPN only in texts for the
  user. `text_layout.rs` and `s52_styles.rs` follow OpenCPN closely: they are
  checked line by line, and what was taken from it stays on the Pi or is
  written anew. Symbols and S-52 colours come from the Pi when it connects;
  they are not part of the app.
- **The protocol document** gets a free licence, so that others may write
  clients.
- **App Store:** the app must be of use to a reviewer without a boat: a
  built-in demo with a NOAA chart (public domain) and a recorded trip.

## o-charts' conditions

Their letter (October 2026) covers "all members of client/server
architectures". Its conditions are the requirements here: a release that
misses one is not shipped.

| Condition | How it is kept |
|---|---|
| No unencrypted chart or rendering remains anywhere | Tiles in memory only, on both sides, dropped when the session ends; no disk cache; TLS on the Wi-Fi. iOS photographs every app that goes to the background, onto disk: the app covers the chart first |
| Agreement always on hand | Manx sends its text; the app has it in its menu and shows it before the first licensed tile |
| Users know the charts are not official | The app says so with the agreement, as Manx does |
| Number of installs respected | The charts and their keys are installed once, on the Pi. The iPad holds neither |
| No web service for third parties | Local network only, paired devices only, a small fixed number |
| Programs "derived from OpenCPN" | Manx is, and it alone opens, decrypts and interprets the charts. The app draws what Manx has prepared |

## Safety

- **Lost link:** after 5 s the boat turns grey and the app says "NO LINK" and
  for how long. An old position never passes for a live one. The chart in
  memory stays usable.
- **Alarms ring on the Pi too.** iOS puts an app in the background to sleep,
  so the iPad rings only while the app is on its screen, and says so. It is a
  second screen, never the only watch.
- **Man overboard** is confirmed on the iPad only once the Pi has it. Without
  a link the app marks the iPad's own GPS position and says that it did.

## Pairing

Manx shows its address and a code of 12 characters (`manx --serve` prints
them). They are typed into the app once. Each side proves with the code that
it knows it and has seen the same key, so nobody in between can pose as the
Pi. Without that nothing is served, charts least of all. A paired device can
do everything Manx can, and can be removed in Manx.

## Which Pi

| Board | Manx on its own screen | Server for the app |
|---|---|---|
| Pi Zero, Zero W | No | No: one slow core |
| Pi Zero 2 W | No | The goal; to be measured |
| Pi 4 | Not tested | Expected to be fine; to be measured |
| **Pi 5** | **Yes, tested** | **Yes, the target** |

Drawing on a Pi needs Vulkan or OpenGL ES 3, which the Zeros' graphics chip
does not have. The server does not draw, so that does not rule them out as a
server, and its memory fits in a Zero 2 W's 512 MB. What is left is speed.
o-charts' helper is built for ARMv6 (`linuxarm`) and up, so both can decrypt.

## Steps

1. **Proof on the devices** (`ios/`): Manx's look, touch, the keyboard and a
   moving test chart on an iPad and an iPhone. Tested from 5 January 2027.
2. **Core and Screen apart,** Manx unchanged on the screen (the golden
   pictures prove it).
3. **Server in Manx:** the switch, `--serve`, pairing. Measured on the Pi 5
   with the Danish charts, target under half a second for a new screen, and on
   a Zero 2 W when there is one.
4. **`manx-ui` and the app,** as a Linux program: the same picture as Manx.
5. **Phone layout.**
6. **The Apple part:** the chart covered in the background, alarm sound, GPS
   for a man overboard without a link.
7. **App Store,** with the demo.

# The iPhone and iPad companion

A design, not built yet. Written 2026-12-23.

**In one line:** Manx on the boat's Raspberry Pi decrypts and draws; the app
shows the pictures and sends back what the finger did.

```
 boat's Pi (GPL)                                iPhone / iPad (not GPL)
 oexserverd ─► Manx: charts, S-52, routing,     app: shows the picture, draws
               alarms, logbook, Signal K        boat, AIS and route over it,
                    │                           buttons, alarms sound
                    └── "Share with iPad" ◄── Wi-Fi, TLS WebSocket ──►┘
```

## Why this shape

| Way | Verdict |
|---|---|
| Port Manx to iOS | No: `oexserverd` does not exist for iOS, and the GPL and the App Store do not mix |
| Send chart data, draw on the iPad | No: decrypted charts would leave the Pi, and S-52 drawing would have to be written again without OpenCPN's code |
| Send map tiles (AvNav's way) | Works, but names are cut at tile edges and lie on their side when the chart is turned |
| **Send one picture per view** | **Chosen**: Manx's own drawing, exactly, with names upright. Its capture code already does most of it |

The picture is half as large again as the screen, so a pan has something to
show at once; pinching scales the old picture until the new one arrives.
While the boat is followed a new picture is needed only every few minutes.
Boat, AIS, route and man overboard are drawn by the app and move freely.

## The two programs

**On the Pi: Manx itself**, with a switch "Share with iPad". No separate
server: the charts are already open there. `manx --serve` does the same on a Pi
without a screen. Each view is drawn off screen, by the same renderer, one
at a time. Nothing new to install: `tungstenite` serves WebSockets as well as
it calls them, and `rustls` is already in. Only making the Pi's own key needs a
small new library (`rcgen`), to be approved then.

**On the iPad: a small Swift app**, written from nothing. It has no Manx or
OpenCPN code, symbols or fonts in it: a new repository, its own licence.

### What goes over the wire

One documented WebSocket: JSON for facts, JPEG for pictures.

| App → Pi | Pi → app |
|---|---|
| view: centre, scale, rotation, size, palette, number | picture: its number and the exact view it shows |
| "what is here?" at a position | the same answer as the chart query in Manx |
| man overboard, silence, anchor | boat, AIS, alarms, twice a second |
| go to, follow, stop | route, guidance, ETA |

The Pi does all the thinking: one route, one alarm list, one logbook, whoever
pressed the button.

## Licence

- **GPL:** two programs that talk over a documented network protocol are
  separate works, which is how the FSF's GPL FAQ sees sockets. That holds as long as
  the app has no GPL code in it and the messages stay plain facts and
  pictures. Manx on the Pi stays GPL, and so does its server part.
- **The protocol document** gets a free licence, so that others may write clients.
- **App Store:** the app must be of use to a reviewer without a boat: a built-in demo with
  a NOAA picture (public domain) and a recorded trip.

## o-charts' conditions

Their letter speaks of "all members of client/server architectures", so the
shape is foreseen, but **they must say yes in writing before anything is
shipped**.

| Condition | How it is kept |
|---|---|
| No unencrypted chart or rendering remains anywhere | Pictures in memory only, on both sides; no disk cache; TLS on the Wi-Fi. iOS photographs every app that goes to the background, onto disk: the app covers the chart first |
| Agreement always on hand | Manx sends its text; the app has it in its menu and shows it before the first licensed picture |
| Number of installs respected | The charts stay installed once, on the Pi. Whether a paired iPad counts is their call |
| No web service for third parties | Local network only, paired devices only, a small fixed number |
| "Derived from OpenCPN" | True of Manx. The app is not, and only shows Manx's pictures |

Ask them:

1. May the owner's iPad show pictures that the owner's Pi has drawn, on the boat's own network, kept
   in memory only?
2. Does a paired device count as an install? How many are allowed?
3. Is TLS with pairing enough, or do you require something like AvNav's
   token scheme?
4. May an app that is not GPL and not derived from OpenCPN show these pictures?

## Safety

- **Lost link:** after 5 s the boat turns grey and the app says "NO LINK" and
  for how long. An old position never passes for a live one.
- **Alarms ring on the Pi too.** iOS puts an app in the background to sleep, so
  the iPad rings only while the app is on its screen, and says so. It is a second
  screen, never the only watch.
- **Man overboard** is confirmed on the iPad only once the Pi has it. Without a link the
  app marks the iPad's own GPS position and says that it did.

## Pairing

Manx shows a QR code with its address, the fingerprint of its key and a secret.
The app scans it once. Without the secret nothing is served, charts least of
all. A paired device can be removed in Manx.

## Which Pi

| Board | Manx on its own screen | Server for the app |
|---|---|---|
| Pi Zero, Zero W | No | No |
| Pi Zero 2 W | No | No |
| Pi 4, 2 GB or more | Not tested | Probably; to be measured |
| **Pi 5** | **Yes, tested** | **Yes, the target** |

Both Zeros have 512 MB and a VideoCore IV graphics chip, which has neither Vulkan nor
OpenGL ES 3, and `wgpu` needs one of them. Drawing on the processor instead
was measured on one core of a PC (Boston harbour, one 1400 × 1100 view): 383 MB and 21 s of
processor time from start to finished picture. A Zero's core is many times
slower, and its memory would be full. AvNav, which draws on the processor
by design, suggests a Pi 3B+ with 1 GB for its server.

o-charts' helper is not the obstacle: it is built for ARMv6 (`linuxarm`), so
even the first Zero could decrypt. A Zero can still be the boat's **Signal K
server**, with Manx on a Pi 5 or a tablet.

## Steps

1. **Ask o-charts** the four questions. Nothing else depends on so little work.
2. **Try the idea at no cost:** Raspberry Pi OS has VNC built in. Manx on
   the Pi, any VNC app on the iPad. Same interface, one shared screen.
   Use the free NOAA charts until o-charts has answered.
3. **Server in Manx,** with a bare test page. Measure on the Pi 5, with
   an iPad's 2732 × 2048 pixels: time to a new picture, target under half a second.
   If it is missed, tiles or smaller pictures; decide then.
4. **App, first release:** pairing, chart, boat, AIS, "what is here?", man
   overboard, alarms, the agreement.
5. **Routes, then weather,** as the first release proves itself.

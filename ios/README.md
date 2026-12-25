# Manx on an iPad or iPhone, as a test

Step 1 of `doc/ios-companion.md`: does the drawing, touch and keyboard code
that the companion app will share with Manx work well on iOS? The quickest way
to know is to run Manx itself, with NOAA charts of Boston.

This is a **private test build**, for devices of your own. It is not the
companion, cannot open o-charts, makes no alarm sound, and must not go to the
App Store: it is all of Manx, GPL parts included.

## Install it

Needs a Mac with Xcode, Rust, and any Apple ID.

1. Connect the iPad or iPhone with a cable and trust the Mac.
2. Open `ios/Manx.xcodeproj`.
3. Click *Manx* at the top left, then *Signing & Capabilities*, and choose
   your name under *Team*. If Xcode says the identifier is taken, add
   something to the end of *Bundle Identifier*.
4. Choose the device at the top of the window and press ▶. The first build
   takes some minutes.
5. The first time, the device asks for two permissions: *Settings › Privacy &
   Security › Developer Mode*, and *Settings › General › VPN & Device
   Management › Trust*.

With a free Apple ID the app stops after 7 days; press ▶ again.

## What to try, five minutes on each device

- [ ] The chart of Boston appears, sharp, and fills the screen.
- [ ] Pan, pinch and turn with two fingers: does it feel like Apple Maps?
- [ ] Nothing important is under the notch, the clock or the bottom bar.
- [ ] Turn the device: the picture follows, not stretched.
- [ ] Where to?: the keyboard comes, letters arrive, it goes away again.
- [ ] Scroll a long window (Display) with a finger.
- [ ] Leave the app for a minute, come back: it goes on where it was.
- [ ] The device does not get hot after ten minutes.

On the iPhone the windows are cramped: the phone layout is step 5.

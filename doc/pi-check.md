# Check on the Raspberry Pi, before 0.7

What no test on another machine can tell: the real board, screen, sound,
fingers and o-charts. About an hour, and one night. Write down what is wrong
and the time: the log has the rest.

**Before you start**
- [ ] Copy the settings folder, so 0.6.1 can come back.
- [ ] Install over 0.6.1: charts, routes, boat and connection are still there.
- [ ] The first start converts the free charts once more; it takes longer.

**Charts**
- [ ] The Danish o-charts open, and their agreement can be read in Charts.
- [ ] Your harbour: depths, buoys and lights beside a plotter or paper you trust.
- [ ] A place where two charts overlap: no lines of the coarse one over the fine one.
- [ ] A wreck or rock with an uncertain position has "PA" beside it.
- [ ] Zoom and move with two fingers for a few minutes: no holes, no jerks.

**Safety: must all ring, through the real loudspeaker**
- [ ] Anchor alarm: set a small circle and let the boat (or the simulator) out.
- [ ] Depth alarm: set it deeper than the water you are in.
- [ ] A ship on a collision course: try the simulator.
- [ ] Pull the network cable: the position turns old and Manx says so.
- [ ] MOB: press it by accident once. Is it easy to undo, and hard to miss?
- [ ] Silence one alarm: another one still rings.

**Routes and weather**
- [ ] A route you know well, sailing and by motor: would you go that way?
- [ ] One with a bridge: the clearance is right for your mast.
- [ ] Follow it with the simulator: the steering words are the right way round.
- [ ] Without internet: the weather says how old it is.

**Notes**
- [ ] Press on the chart, write a note, start again: it is still there.

**One night**
- [ ] 24 hours running with the boat's data. In the morning it is as quick as
      the evening before, and `ps -o rss= -C manx` is under 700,000.
- [ ] Pull the plug while it runs. It starts again with routes, notes and MOB,
      and goes on with the route it was following.

**On the Mac**
- [ ] `tools/golden.sh --update`, after a look at the pictures.

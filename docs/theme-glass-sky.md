# SimMixer settings window: "glass and sky" look (Dean's choice)

Source: Dean's Jarvis dashboard artifact ("Jarvis rotating house"), which he calls the
N27 glass-and-sky theme. Match it; don't invent a new style.

## Background (sky)
- Vertical gradient: #5aa7e6 (top) -> #a9d4f5 (55%) -> #e9f4fb (bottom). Page fallback #9fcbee.
- Soft sun glow: radial #fff6c8 at 95% -> transparent, top-right.
- Optional: a few white ellipse clouds (75% opacity) and layered hills
  #8fb3c9 / #6f9a86 / #5c8a6c along the bottom.

## Glass panels
- background rgba(255,255,255,.42); blur 22px + saturate 1.4
- 1px border rgba(255,255,255,.6); radius 30px (pills 40px)
- shadow 0 20px 50px -24px rgba(20,40,60,.45)
- dividers rgba(29,43,54,.15)

## Colours
- ink #1d2b36, soft text #5d6f7e, line #c9d6e0
- accent amber #f5b23c (bg #fff1d2), good/green #2fa66a, info blue #1f7f9f
- primary button: ink #1d2b36 pill with white text
- Brand: Dean's red 40 logo (assets/simmixer.ico, logo512.png) in the title area.

## Type
- Headings/numbers: Outfit 200-600 (big thin numerals for dB / delay)
- Body: Atkinson Hyperlegible 400/700
- Bundle the font files; no web fetch at runtime.

## Night variant
- glass rgba(20,30,55,.42), border rgba(255,255,255,.14)
- text #eef4fb, soft #a9bbd0, primary button amber #f5b23c with #2a1a00 text

## Layout idea for SimMixer
- Four glass cards, one per knob channel (Master, Spotter, Game, Chat):
  big thin level number, meter, EQ preset, cable.
- Glass pill nav at the bottom: Mixer / EQ / Mic / Devices / Health.
- Status pill top-right: green dot + "Everything's working" or the problem.

## Implementation note
Real backdrop blur needs either Win11 Acrylic/Mica, or a WebView2 window rendering
this CSS directly. WebView2 matches the look exactly. It runs out of process, so keep
it off the audio thread and open it only from the tray.

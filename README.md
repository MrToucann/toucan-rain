# Toucan Rain

A Vanilla+ rain overhaul for Leonida: a native Linux PengVIn mod (ABI `1.6`) for GTA VI build
`1.0.2.1`.

## Features
- **A/B master toggle:** the `Mod enabled` setting, or the `Toggle Mod / Vanilla Rain` button and
  hotkey, switches to vanilla rain and back. Weather buttons and Dry Roads Now keep working.
- **Quick-trigger rain and storm controls:** Settings buttons and bindable hotkeys for drizzle,
  rain, heavy rain, thunderstorm, tropical storm, squall, lightning strike, clear and dry roads,
  plus a preset cycle.
- **Florida squall director:** passing squalls, mostly in the afternoon (Off, Realistic Florida
  or Frequent).
- **Lingering puddles and dry-out:** roads stay wet after the rain and dry gradually, faster in
  the midday sun and slower at night or under overcast.
- **Recorded rain and thunder:** CC0 car cabin and metal shelter audio, and thunder delayed by
  distance at 343 m/s. A sealed car muffles the thunder, and each bolt is aimed where its
  thunder pans from. The game's own open-air rain is left untouched.
- **Live 3D rain particle tuning:** density, wind slant, mist and splashes, and volume spread.

## Controls and settings
`Pause -> Settings -> PengVIn -> Mods -> Toucan Rain`

The weather actions can also be bound to keys. Audio volumes, dry-out time, puddle depth,
weather transition time, an optional manual weather timer (off by default) and particle tuning
are all adjustable there.

## Install
Requires PengVIn with mod ABI `1.6` and title build `1.0.2.1`.

1. Extract the release ZIP into `~/.local/share/PengVIn/mods/`, so the files sit in
   `mods/toucan-rain/`.
2. Enable **Toucan Rain** in PengVIn Launcher -> Mods (new mods start disabled).

## Compatibility
Coexists cleanly with **Real Tides** and **Toucan HUD**.

## Build from source
The `pengvin-mod` crate is vendored in `sdk/pengvin-mod` (MIT), so no PengVIn checkout is
needed:

```sh
cargo test --release --locked
cargo build --release --locked   # target/release/libtoucan_rain.so
```

Copy `libtoucan_rain.so`, `mod.toml`, `icon.svg` and `sounds/` into
`~/.local/share/PengVIn/mods/toucan-rain/`.

## Audio credits
All recordings are CC0 1.0 Public Domain, from Freesound (also in
[sounds/CREDITS.txt](sounds/CREDITS.txt)):

| File | Source |
|---|---|
| `car_rain_light.wav`, `metal_shelter.wav` | "RAINMetl_Light Rain On Metal" by petruchio_ru (#806145) |
| `car_rain_heavy.wav` | "big rain on the metal roof" by musmaster (#693095) |
| `thunder_1.wav` | "Thunder Clap OWB KY 441x16.wav" by Dave Welsh (#194364) |
| `thunder_2.wav` | "Thunder clap" by foranjeff (#862637) |

## License
MIT, see [LICENSE](LICENSE).

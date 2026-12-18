# vdiff

A video diffed against itself. `vdiff` reads a recording and writes a contact sheet: one PNG of the frames where the picture changed, each cell labelled with its time and its changed regions outlined in red, so a glance at the sheet tells what a watch of the film would.

It is made for screen recordings read by a model or by a person in a hurry: a demo take, a test run, a bug report.

## Use

```
vdiff <film> [--out PATH] [--threshold 0..1] [--tolerance 0..255]
             [--split SECONDS,..] [--from S] [--to S] [--clock HH:MM:SS.fff]
```

`vdiff take.mkv` writes, beside the film:

- `take.contact-sheet.png`: the whole sheet, four cells across, for a person's screen.
- `take.contact-sheet.band<n>.png`: the same sheet in bands of four rows. An image tool shrinks a tall picture until no cell on it can be read, so a model reads the bands, in order, and never the whole sheet.

It prints the sheet's path and its cell count, and when the sheet filled up (100 cells), the second from which changes are not on it.

- `--threshold`: the share of the picture that must change for a frame to be kept. Default 0.02.
- `--tolerance`: how far a colour channel must move before its pixel counts as changed, which keeps a lossy codec's noise out. Default 8.
- `--split`: the seconds where the pieces of a compilation start; each piece also gets a sheet of its own.
- `--from`, `--to`: keep the sheet to a span of the film.
- `--clock`: the time of day of the first frame; cells are then labelled with the time of day.

`src/main.rs` documents each in full.

## How it picks frames

Each frame is shrunk to a preview and compared with the last frame that was kept, not the one before it, so a slow change adds up until it crosses the threshold. A run of more than six kept frames in a second (a pan, a scroll, an animation) is thinned to seven. Each kept frame is then compared at full size with the cell before it, and the changed tiles are merged into the outlined regions. `src/lib.rs` gives the measurements behind every constant.

## Install

Needs `ffmpeg` on PATH.

```
cargo install --path .
```

The library (`vdiff::Collector`, `vdiff::write_sheet`) takes decoded RGB frames and needs no ffmpeg.

## Origin and licence

The selection and region code is ported from the `record start --contact-sheet` feature of [agent-browser](https://github.com/vercel-labs/agent-browser) (`cli/src/native/recording.rs`, Copyright 2025 Vercel Inc., Apache-2.0; a copy of that licence is in `licenses/`). agent-browser selects live from a page's lossless screencast; this runs after the fact over a decoded film, and the head of `src/lib.rs` lists what was changed for that. The crate grew inside upfront, a private project, as its `sheet` crate, and the takes its comments measure are upfront's.

Everything else is MIT (`LICENSE`).

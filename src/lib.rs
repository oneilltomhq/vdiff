//! A take's contact sheet: one PNG of the frames where the picture
//! changed, each cell labelled with its take-second (or time of day) and its changed
//! regions outlined, so a glance at the sheet tells what a watch of the
//! take would.
//!
//! Ported from agent-browser's `record start --contact-sheet`
//! (`cli/src/native/recording.rs`: `ContactSheetCollector`,
//! `changed_pixel_ratio`, `changed_pixel_regions`, `render_contact_cell`,
//! `write_contact_sheet`), which selects live from a page's screencast.
//! Here it runs after the fact over the frames of a recorded film
//! (`src/main.rs` decodes them with ffmpeg: the shell's mkv, or a
//! browser playground's mp4), and differs where a decoded VP8
//! film differs from a screencast:
//!
//! - **Tolerance.** A pixel has changed when a channel moved by more than
//!   [`Params::tolerance`], not when it differs at all. See there.
//! - **Threshold.** [`DEFAULT_THRESHOLD`] is 2%, not 5%, so that the
//!   talk pane's replies are kept. See there.
//! - **Camera moves.** A pan or a zoom changes every pixel for as long as
//!   it lasts. The burst rule (more than [`BURST_RATE`] candidates within
//!   [`BURST_WINDOW_MS`]) is what keeps that to a few cells; the pan test
//!   below holds it to that. Over the ground's grid a pan's changed
//!   pixels are one strip per moved line, which the region finder would
//!   outline one by one; such a comb is drawn as the whole frame (see
//!   [`COMB_REGIONS`]).
//! - **The cell budget.** A sheet holds [`MAX_CELLS`]; changes after the
//!   budget is spent are not on it, and [`Collector::finish_with_overflow`]
//!   says from when. A long film fits only at a threshold that hides a
//!   quiet take's changes, so `vdiff --split` also writes one sheet per
//!   piece of it at the default.
//! - **Bands.** The whole sheet is 2600 px wide and up to 25 rows tall,
//!   and a model's image tool shrinks a picture that tall until no cell
//!   on it can be read; every agent that read a sheet first cut it into
//!   strips by hand. So the sheet is also written as bands of
//!   [`BAND_ROWS`] rows, `<take>.contact-sheet.band<n>.png`, each short
//!   enough to read whole. A reader opens every band; the whole sheet is
//!   for a person's screen.
//! - **The pointer.** The readout draws the pointer and the chords onto
//!   the canvas, so they are in the diff like anything else. Nothing
//!   excludes them: a pointer is far under the threshold's share of the
//!   picture, at rest or moving, and a chord label shows up as a region
//!   in a cell selected for something bigger.
//! - **No cursor overlay.** agent-browser composites the page's cursor
//!   into each cell; our pointer is already in the picture.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

/// A frame counts as changed when this share of its preview's pixels
/// changed since the last frame that did.
///
/// agent-browser's is 0.05. On our canvas the talk pane's text is what a
/// take is about between layout moves (the typed sentence, the agent's
/// reply), and one reply is 2-4% of the picture: at 0.05 the shards take
/// lost every reply, among them the one saying the shards were off view.
/// 0.02 keeps them for 14 more cells there and one on the landed walk;
/// 0.01 adds a cell per few typed words.
pub const DEFAULT_THRESHOLD: f64 = 0.02;
/// See [`Params::tolerance`].
pub const DEFAULT_TOLERANCE: u8 = 8;
/// Cells in a sheet, the last frame of the take included.
pub const MAX_CELLS: usize = 100;

const COLUMNS: u32 = 4;
/// Rows per band: four rows of 1080p cells are about 1600 px tall,
/// which an image tool shows at a size a cell's text still reads.
pub const BAND_ROWS: u32 = 4;
const CELL_WIDTH: u32 = 640;
const LABEL_HEIGHT: u32 = 24;
const GAP: u32 = 8;
/// Selection compares area-averaged previews this wide, not the full
/// frames: cheaper, and averaging keeps a one-pixel line between sample
/// points.
const PREVIEW_WIDTH: u32 = 320;
const TILE: u32 = 8;
const MIN_TILE_PIXELS: u32 = 4;
const MIN_REGION_PIXELS: u64 = 8;
const REGION_PADDING_TILES: u32 = 1;
const REGION_MERGE_GAP_TILES: u32 = 4;
/// When the regions are a camera move seen piecemeal, they are drawn as
/// one region the size of the frame (see [`changed_pixel_regions`]): when
/// at least [`COMB_REGIONS`] of them together cover [`COMB_COVER`] of the
/// frame, or at least [`COMB_MANY_REGIONS`] reach across [`COMB_SPAN`] of
/// it both ways.
///
/// A pan over the ground moves every line of its grid, and on a dark
/// ground the lines are all that changed. Each moved line is a strip one
/// or two tiles wide, the lines are further apart than the merge gap, so
/// the strips never join: world-v0's pans (12-14 s, 26-29 s) drew 5 to
/// 38 narrow boxes a cell, a comb that hid the panes behind it. Measured
/// there, a pan's cells have 5-38 regions whose boxes cover 30-86% of the
/// frame and reach across 97-100% of it. Every other cell of that take
/// covers at most 27% (a pane opening is 20%), and the two with many
/// regions are not moves: 12 boxes inside one pane as its page loads
/// (spanning 43% by 46%), and 10 boxes as the overlook outlines three
/// grounds (covering 46%). Hence:
///
/// - **Five, covering half.** A pan's cell is half box or more from its
///   first frame, and five pieces is more than one or two panes changing
///   together (two panes reloading side by side cover half the frame, and
///   keep their two boxes).
/// - **Sixteen, spanning three quarters.** A pan's later cells, the lines
///   moved only a little, cover as little as 30%, but in 20 or more
///   strips from edge to edge. Sixteen is above the overlook's 10 and the
///   13 separate changes `regions_cover_every_flyout_row_and_distant_change`
///   holds apart, and the three quarters keeps a page loading in one pane
///   to its boxes however many it has.
const COMB_REGIONS: usize = 5;
const COMB_COVER: f32 = 0.5;
const COMB_MANY_REGIONS: usize = 16;
const COMB_SPAN: f32 = 0.75;
pub const BURST_WINDOW_MS: u64 = 1_000;
/// agent-browser's is 25: a screencast sends a frame only when the page
/// paints, so 25 a second is a scroll. Our recorder writes 30 frames a
/// second whatever happens, and a slow camera move on the canvas makes a
/// candidate of two frames in three, which at 25 never counts as a burst
/// and filled the shards take's sheet with cells 33 ms apart. The rate
/// only decides whether a run is thinned; a burst keeps [`BURST_FRAMES`],
/// so a run of up to seven is kept whole either way.
pub const BURST_RATE: usize = 6;
pub const BURST_QUIET_MS: u64 = 250;
pub const BURST_FRAMES: usize = 7;

const BACKGROUND: [u8; 3] = [17, 24, 39];
const OUTLINE: [u8; 3] = [239, 68, 68];

/// The knobs `vdiff` takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// The share of the preview's pixels that must have changed since the
    /// last candidate for a frame to be one. 0 to 1.
    pub threshold: f64,
    /// How far a channel must move (0-255) before its pixel counts as
    /// changed: in selection as it is, in the outlined regions four times
    /// it (see [`Params::region_tolerance`]).
    ///
    /// It exists because our frames come back through VP8. agent-browser
    /// compares a screencast's lossless pixels exactly; a decoded VP8
    /// frame of a picture that did not change still differs from the last
    /// one at text edges and in dark gradients, more so across a keyframe
    /// (every 2 s in our takes). On the preview, 15-20% of a still
    /// picture's pixels differ from a frame some seconds earlier, which at
    /// a 2% threshold puts a cell on every keyframe; moved by more than 4
    /// they are under 0.1%. 8 leaves room above that and still sees a
    /// subtle change, such as a panel tinted 14 levels.
    pub tolerance: u8,
    /// The time of day of the film's first frame, in ms after midnight.
    /// When it is set, a cell is labelled with the time of day it shows
    /// (`18:42:07.30`) instead of its take-second, so a sheet cut from a
    /// film that runs all day (void's) can be read against a log on the
    /// same clock. Selection does not look at it.
    pub clock: Option<u64>,
}

impl Default for Params {
    fn default() -> Self {
        Params { threshold: DEFAULT_THRESHOLD, tolerance: DEFAULT_TOLERANCE, clock: None }
    }
}

impl Params {
    /// The regions compare full frames, where no averaging hides the
    /// codec's noise: between two frames of the shards take's 10-second
    /// still, 13% of the 8-pixel tiles have four pixels moved by more than
    /// 8, and they merge into one region the size of the frame; by more
    /// than 32, 0.02%. So four times the selection's tolerance, 32 by
    /// default.
    pub fn region_tolerance(&self) -> u8 {
        self.tolerance.saturating_mul(4)
    }
}

/// An RGB picture, three bytes a pixel, rows top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Rgb {
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Rgb {
        assert_eq!(data.len(), width as usize * height as usize * 3, "an RGB picture is 3 bytes a pixel");
        Rgb { width, height, data }
    }

    pub fn filled(width: u32, height: u32, color: [u8; 3]) -> Rgb {
        Rgb::new(width, height, color.repeat(width as usize * height as usize))
    }

    pub fn from_fn(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Rgb {
        let mut data = Vec::with_capacity(width as usize * height as usize * 3);
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&f(x, y));
            }
        }
        Rgb::new(width, height, data)
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let i = (y as usize * self.width as usize + x as usize) * 3;
        [self.data[i], self.data[i + 1], self.data[i + 2]]
    }

    pub fn put(&mut self, x: u32, y: u32, color: [u8; 3]) {
        let i = (y as usize * self.width as usize + x as usize) * 3;
        self.data[i..i + 3].copy_from_slice(&color);
    }

    fn pixels(&self) -> impl Iterator<Item = &[u8; 3]> {
        self.data.as_chunks::<3>().0.iter()
    }

    /// Resized by averaging the source pixels under each output pixel
    /// (at least one), so a downscale keeps thin lines as a fainter line.
    pub fn resized(&self, width: u32, height: u32) -> Rgb {
        let span = |out: u32, of: u32, from: u32| {
            let a = (out as u64 * from as u64 / of as u64) as u32;
            let b = (((out + 1) as u64 * from as u64 / of as u64) as u32).max(a + 1).min(from);
            (a.min(from - 1), b)
        };
        let xs: Vec<(u32, u32)> = (0..width).map(|x| span(x, width, self.width)).collect();
        let mut data = Vec::with_capacity(width as usize * height as usize * 3);
        for y in 0..height {
            let (y0, y1) = span(y, height, self.height);
            for &(x0, x1) in &xs {
                let mut sum = [0u32; 3];
                for sy in y0..y1 {
                    let row = sy as usize * self.width as usize;
                    for sx in x0..x1 {
                        let i = (row + sx as usize) * 3;
                        sum[0] += self.data[i] as u32;
                        sum[1] += self.data[i + 1] as u32;
                        sum[2] += self.data[i + 2] as u32;
                    }
                }
                let n = (y1 - y0) * (x1 - x0);
                data.extend(sum.map(|s| ((s + n / 2) / n) as u8));
            }
        }
        Rgb::new(width, height, data)
    }
}

fn differs(a: &[u8; 3], b: &[u8; 3], tolerance: u8) -> bool {
    a.iter().zip(b).any(|(&a, &b)| a.abs_diff(b) > tolerance)
}

/// The share of pixels that changed by more than `tolerance`.
pub fn changed_pixel_ratio(before: &Rgb, after: &Rgb, tolerance: u8) -> f64 {
    if before.dimensions() != after.dimensions() {
        return 1.0;
    }
    let (width, height) = after.dimensions();
    if width == 0 || height == 0 {
        return 0.0;
    }
    let changed = before.pixels().zip(after.pixels()).filter(|(a, b)| differs(a, b, tolerance)).count();
    changed as f64 / (width as u64 * height as u64) as f64
}

/// The bounds, as shares of the frame (x, y, width, height), of the
/// clusters of 8-pixel tiles that changed: a tile has changed when 4 of
/// its pixels did, touching tiles are one region, a region under 8
/// pixels is dropped, regions within 4 tiles of each other merge, and
/// each is padded by a tile. Regions that are a camera move seen in
/// pieces (the rule at [`COMB_REGIONS`]) are one region, the whole frame.
pub fn changed_pixel_regions(before: &Rgb, after: &Rgb, tolerance: u8) -> Vec<[f32; 4]> {
    if before.dimensions() != after.dimensions() {
        return vec![[0.0, 0.0, 1.0, 1.0]];
    }
    let (width, height) = after.dimensions();
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let tiles_wide = width.div_ceil(TILE);
    let tiles_high = height.div_ceil(TILE);
    let mut tile_counts = vec![0u32; (tiles_wide * tiles_high) as usize];
    for (index, (a, b)) in before.pixels().zip(after.pixels()).enumerate() {
        if differs(a, b, tolerance) {
            let tile_x = (index % width as usize) as u32 / TILE;
            let tile_y = (index / width as usize) as u32 / TILE;
            tile_counts[(tile_y * tiles_wide + tile_x) as usize] += 1;
        }
    }
    // (pixels, min tile x, min tile y, max tile x, max tile y)
    let mut components: Vec<(u64, u32, u32, u32, u32)> = Vec::new();
    for start_y in 0..tiles_high {
        for start_x in 0..tiles_wide {
            let start = (start_y * tiles_wide + start_x) as usize;
            if tile_counts[start] < MIN_TILE_PIXELS {
                continue;
            }
            let mut pixels = tile_counts[start] as u64;
            tile_counts[start] = 0;
            let mut pending = VecDeque::from([(start_x, start_y)]);
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (start_x, start_y, start_x, start_y);
            while let Some((x, y)) = pending.pop_front() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                for ny in y.saturating_sub(1)..=(y + 1).min(tiles_high - 1) {
                    for nx in x.saturating_sub(1)..=(x + 1).min(tiles_wide - 1) {
                        let neighbor = (ny * tiles_wide + nx) as usize;
                        if tile_counts[neighbor] >= MIN_TILE_PIXELS {
                            pixels += tile_counts[neighbor] as u64;
                            tile_counts[neighbor] = 0;
                            pending.push_back((nx, ny));
                        }
                    }
                }
            }
            if pixels >= MIN_REGION_PIXELS {
                components.push((pixels, min_x, min_y, max_x, max_y));
            }
        }
    }
    let gap = REGION_MERGE_GAP_TILES;
    // Revisit every pair after a union: the larger region may now reach
    // one inspected earlier.
    let mut index = 0;
    while index < components.len() {
        let mut other = index + 1;
        while other < components.len() {
            let (_, ax1, ay1, ax2, ay2) = components[index];
            let (_, bx1, by1, bx2, by2) = components[other];
            let close = ax1 <= bx2.saturating_add(gap)
                && bx1 <= ax2.saturating_add(gap)
                && ay1 <= by2.saturating_add(gap)
                && by1 <= ay2.saturating_add(gap);
            if close {
                let merged = components.swap_remove(other);
                let c = &mut components[index];
                c.0 += merged.0;
                c.1 = c.1.min(merged.1);
                c.2 = c.2.min(merged.2);
                c.3 = c.3.max(merged.3);
                c.4 = c.4.max(merged.4);
                index = 0;
                other = 1;
            } else {
                other += 1;
            }
        }
        index += 1;
    }
    components.sort_by_key(|&(_, min_x, min_y, _, _)| (min_y, min_x));
    let regions: Vec<[f32; 4]> = components
        .into_iter()
        .map(|(_, tx1, ty1, tx2, ty2)| {
            let min_x = tx1.saturating_sub(REGION_PADDING_TILES) * TILE;
            let min_y = ty1.saturating_sub(REGION_PADDING_TILES) * TILE;
            let max_x = ((tx2 + REGION_PADDING_TILES + 1) * TILE).min(width);
            let max_y = ((ty2 + REGION_PADDING_TILES + 1) * TILE).min(height);
            [
                min_x as f32 / width as f32,
                min_y as f32 / height as f32,
                (max_x - min_x) as f32 / width as f32,
                (max_y - min_y) as f32 / height as f32,
            ]
        })
        .collect();
    if is_comb(&regions) {
        return vec![[0.0, 0.0, 1.0, 1.0]];
    }
    regions
}

/// Whether `regions` (shares of the frame, padded) are a camera move seen
/// in pieces: see [`COMB_REGIONS`].
fn is_comb(regions: &[[f32; 4]]) -> bool {
    let cover: f32 = regions.iter().map(|[_, _, w, h]| w * h).sum();
    let (mut left, mut top, mut right, mut bottom) = (1.0f32, 1.0f32, 0.0f32, 0.0f32);
    for [x, y, w, h] in regions {
        left = left.min(*x);
        top = top.min(*y);
        right = right.max(x + w);
        bottom = bottom.max(y + h);
    }
    let spans = right - left >= COMB_SPAN && bottom - top >= COMB_SPAN;
    (regions.len() >= COMB_REGIONS && cover >= COMB_COVER) || (regions.len() >= COMB_MANY_REGIONS && spans)
}

#[derive(Clone, Debug)]
struct Frame {
    source: Arc<Rgb>,
    elapsed_ms: u64,
    change_ratio: f64,
}

/// One rendered cell of the sheet.
pub struct Cell {
    pub rendered: Rgb,
    pub elapsed_ms: u64,
}

struct Baseline {
    dimensions: (u32, u32),
    preview: Rgb,
}

/// Takes the frames in order and keeps the ones that changed, thinning
/// bursts: more than [`BURST_RATE`] candidates within [`BURST_WINDOW_MS`]
/// is a burst, held back until [`BURST_QUIET_MS`] pass with no candidate
/// and thinned to [`BURST_FRAMES`] by dropping, one at a time, the frame
/// whose loss costs least (the time its neighbours span, times one plus
/// its change).
pub struct Collector {
    params: Params,
    selected: Vec<Cell>,
    pending: Vec<Frame>,
    burst: bool,
    previous_candidate: Option<Baseline>,
    previous_rendered: Option<Arc<Rgb>>,
    latest: Option<Frame>,
    cell_height: Option<u32>,
    full_at: Option<u64>,
}

impl Collector {
    pub fn new(params: Params) -> Collector {
        Collector {
            params,
            selected: Vec::new(),
            pending: Vec::new(),
            burst: false,
            previous_candidate: None,
            previous_rendered: None,
            latest: None,
            cell_height: None,
            full_at: None,
        }
    }

    fn commit_frame(&mut self, frame: Frame) {
        if self.selected.len() >= MAX_CELLS - 1 {
            self.full_at.get_or_insert(frame.elapsed_ms);
            return;
        }
        let cell = render_cell(
            &frame,
            self.previous_rendered.as_deref(),
            self.cell_height.unwrap_or(1),
            self.params,
        );
        self.previous_rendered = Some(frame.source.clone());
        self.selected.push(cell);
    }

    fn flush_pending(&mut self) {
        for frame in std::mem::take(&mut self.pending) {
            self.commit_frame(frame);
        }
        self.burst = false;
    }

    fn flush_if_quiet(&mut self, elapsed_ms: u64) {
        if self
            .pending
            .last()
            .is_some_and(|last| elapsed_ms.saturating_sub(last.elapsed_ms) >= BURST_QUIET_MS)
        {
            self.flush_pending();
        }
    }

    fn compact_pending_burst(&mut self) {
        while self.pending.len() > BURST_FRAMES {
            let score = |index: usize| {
                let span =
                    self.pending[index + 1].elapsed_ms.saturating_sub(self.pending[index - 1].elapsed_ms);
                span as f64 * (1.0 + self.pending[index].change_ratio)
            };
            let remove = (1..self.pending.len() - 1)
                .min_by(|&a, &b| score(a).partial_cmp(&score(b)).unwrap_or(std::cmp::Ordering::Equal))
                .expect("a burst of more than two frames has an interior frame");
            self.pending.remove(remove);
        }
    }

    fn stage_candidate(&mut self, frame: Frame) {
        self.flush_if_quiet(frame.elapsed_ms);
        self.pending.push(frame);
        if self.burst {
            self.compact_pending_burst();
            return;
        }
        let latest_ms = self.pending.last().map_or(0, |latest| latest.elapsed_ms);
        while self
            .pending
            .first()
            .is_some_and(|first| latest_ms.saturating_sub(first.elapsed_ms) > BURST_WINDOW_MS)
        {
            let frame = self.pending.remove(0);
            self.commit_frame(frame);
        }
        if self.pending.len() > BURST_RATE {
            self.burst = true;
            self.compact_pending_burst();
        }
    }

    /// The next frame of the take, `elapsed_ms` into it.
    pub fn consider(&mut self, source: Rgb, elapsed_ms: u64) {
        self.flush_if_quiet(elapsed_ms);
        // A byte-identical frame (the recorder's videorate repeats one when
        // nothing was drawn) only moves the last frame's time on.
        if let Some(latest) = self.latest.as_mut().filter(|frame| *frame.source == source) {
            latest.elapsed_ms = elapsed_ms;
            return;
        }
        let preview_width = source.width.clamp(1, PREVIEW_WIDTH);
        let preview_height = ((source.height as f64 * preview_width as f64 / source.width.max(1) as f64)
            .round() as u32)
            .max(1);
        let preview = source.resized(preview_width, preview_height);
        self.cell_height.get_or_insert_with(|| {
            ((CELL_WIDTH as f64 * source.height as f64 / source.width.max(1) as f64).round() as u32).max(1)
        });
        let dimensions = source.dimensions();
        let frame = Frame { source: Arc::new(source), elapsed_ms, change_ratio: 0.0 };
        // Compared with the last candidate, not the last frame, so small
        // changes add up instead of each passing under the threshold.
        let change_ratio = self.previous_candidate.as_ref().map_or(1.0, |previous| {
            if previous.dimensions != dimensions {
                1.0
            } else {
                changed_pixel_ratio(&previous.preview, &preview, self.params.tolerance)
            }
        });
        if change_ratio > 0.0 && change_ratio >= self.params.threshold {
            self.stage_candidate(Frame { change_ratio, ..frame.clone() });
            self.previous_candidate = Some(Baseline { dimensions, preview });
        }
        self.latest = Some(frame);
    }

    /// The cells, the take's last frame always among them.
    pub fn finish(self) -> Vec<Cell> {
        self.finish_with_overflow().0
    }

    /// The cells, and the take-ms of the first frame that was selected
    /// but found the sheet full: after it, only the take's last frame is
    /// on the sheet.
    pub fn finish_with_overflow(mut self) -> (Vec<Cell>, Option<u64>) {
        self.flush_pending();
        if let Some(latest) = self.latest.take() {
            if !self.selected.last().is_some_and(|cell| cell.elapsed_ms == latest.elapsed_ms) {
                let cell = render_cell(
                    &latest,
                    self.previous_rendered.as_deref(),
                    self.cell_height.unwrap_or(1),
                    self.params,
                );
                self.selected.push(cell);
            }
        }
        (self.selected, self.full_at)
    }
}

/// `12.43 s`.
fn format_seconds(milliseconds: u64) -> String {
    format!("{}.{:02} s", milliseconds / 1000, (milliseconds % 1000) / 10)
}

/// `18:42:07.30`: the time of day `elapsed` after a first frame at `clock`
/// ms after midnight, wrapping at midnight.
fn format_clock(clock: u64, elapsed: u64) -> String {
    let ms = (clock + elapsed) % 86_400_000;
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}.{:02}", s / 3600, s / 60 % 60, s % 60, (ms % 1000) / 10)
}

/// A cell's label: its take-second, or its time of day when the film's
/// clock is known.
fn cell_label(params: Params, elapsed_ms: u64) -> String {
    match params.clock {
        Some(clock) => format_clock(clock, elapsed_ms),
        None => format_seconds(elapsed_ms),
    }
}

fn glyph_rows(character: char) -> [u8; 7] {
    match character {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110],
        '6' => [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '.' => [0, 0, 0, 0, 0, 0b00100, 0b00100],
        ':' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0],
        's' => [0, 0, 0b01111, 0b10000, 0b01110, 0b00001, 0b11110],
        _ => [0; 7],
    }
}

fn draw_label(image: &mut Rgb, x: u32, y: u32, value: &str) {
    const SCALE: u32 = 2;
    for (index, character) in value.chars().enumerate() {
        for (row, bits) in glyph_rows(character).iter().enumerate() {
            for column in 0..5 {
                if bits & (1 << (4 - column)) == 0 {
                    continue;
                }
                for dy in 0..SCALE {
                    for dx in 0..SCALE {
                        let px = x + index as u32 * 6 * SCALE + column * SCALE + dx;
                        let py = y + row as u32 * SCALE + dy;
                        if px < image.width && py < image.height {
                            image.put(px, py, [255, 255, 255]);
                        }
                    }
                }
            }
        }
    }
}

/// Outlines a region; one under half of `area` is tinted too. A camera
/// move changes the whole frame, and a tint over all of it says nothing
/// the outline does not while it browns the canvas's black.
fn draw_changed_region(image: &mut Rgb, x: u32, y: u32, width: u32, height: u32, area: u32) {
    if width == 0 || height == 0 || image.width == 0 || image.height == 0 {
        return;
    }
    let right = (x + width - 1).min(image.width - 1);
    let bottom = (y + height - 1).min(image.height - 1);
    let tint = (width as u64 * height as u64) * 2 < area as u64;
    // A light tint keeps what changed legible; the solid edge bounds it.
    for py in (y..=bottom).filter(|_| tint) {
        for px in x..=right {
            let p = image.pixel(px, py);
            let mut tinted = [0u8; 3];
            for c in 0..3 {
                tinted[c] = ((p[c] as u16 * 7 + OUTLINE[c] as u16) / 8) as u8;
            }
            image.put(px, py, tinted);
        }
    }
    for thickness in 0..2 {
        let left = x.saturating_sub(thickness);
        let top = y.saturating_sub(thickness);
        let r = (right + thickness).min(image.width - 1);
        let b = (bottom + thickness).min(image.height - 1);
        for px in left..=r {
            image.put(px, top, OUTLINE);
            image.put(px, b, OUTLINE);
        }
        for py in top..=b {
            image.put(left, py, OUTLINE);
            image.put(r, py, OUTLINE);
        }
    }
}

/// Copies `cell` into `canvas` at `x`, `y`; the cell lies inside it.
fn blit(canvas: &mut Rgb, cell: &Rgb, x: u32, y: u32) {
    let stride = canvas.width as usize * 3;
    let row_bytes = cell.width as usize * 3;
    for (row, pixels) in cell.data.chunks_exact(row_bytes).enumerate() {
        let offset = (y as usize + row) * stride + x as usize * 3;
        canvas.data[offset..offset + row_bytes].copy_from_slice(pixels);
    }
}

fn render_cell(frame: &Frame, previous: Option<&Rgb>, cell_height: u32, params: Params) -> Cell {
    let source = frame.source.as_ref();
    let regions = previous
        .map(|before| changed_pixel_regions(before, source, params.region_tolerance()))
        .unwrap_or_default();
    let rendered = source.resized(CELL_WIDTH, cell_height);
    let mut cell = Rgb::filled(CELL_WIDTH, cell_height + LABEL_HEIGHT, BACKGROUND);
    blit(&mut cell, &rendered, 0, LABEL_HEIGHT);
    draw_label(&mut cell, 4, 4, &cell_label(params, frame.elapsed_ms));
    for [rx, ry, rw, rh] in regions {
        draw_changed_region(
            &mut cell,
            (rx * rendered.width as f32).round() as u32,
            LABEL_HEIGHT + (ry * rendered.height as f32).round() as u32,
            (rw * rendered.width as f32).round().max(1.0) as u32,
            (rh * rendered.height as f32).round().max(1.0) as u32,
            rendered.width * rendered.height,
        );
    }
    Cell { rendered: cell, elapsed_ms: frame.elapsed_ms }
}

/// The cells laid four to a row.
pub fn assemble(cells: &[Cell]) -> Option<Rgb> {
    let first = &cells.first()?.rendered;
    let columns = COLUMNS.min(cells.len() as u32).max(1);
    let rows = (cells.len() as u32).div_ceil(columns);
    let width = GAP + columns * (CELL_WIDTH + GAP);
    let height = GAP + rows * (first.height + GAP);
    let mut canvas = Rgb::filled(width, height, BACKGROUND);
    for (index, cell) in cells.iter().enumerate() {
        let x = GAP + index as u32 % columns * (CELL_WIDTH + GAP);
        let y = GAP + index as u32 / columns * (first.height + GAP);
        blit(&mut canvas, &cell.rendered, x, y);
    }
    Some(canvas)
}

pub fn write_png(path: &Path, image: &Rgb) -> std::io::Result<()> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, image.width, image.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(std::io::Error::other)?;
    writer.write_image_data(&image.data).map_err(std::io::Error::other)?;
    writer.finish().map_err(std::io::Error::other)?;
    Ok(())
}

/// `<take>.contact-sheet.png` beside `<take>.mkv`.
pub fn sheet_path(take: &Path) -> std::path::PathBuf {
    take.with_extension("contact-sheet.png")
}

/// The sheet of a film's piece `n` (from 1) beside its whole sheet at
/// `sheet`: `<take>.contact-sheet.<n>.png`.
pub fn piece_path(sheet: &Path, n: usize) -> std::path::PathBuf {
    sheet.with_extension(format!("{n}.png"))
}

/// Band `n` (from 1) of the sheet at `sheet`: `<take>.contact-sheet.band<n>.png`.
pub fn band_path(sheet: &Path, n: usize) -> std::path::PathBuf {
    sheet.with_extension(format!("band{n}.png"))
}

/// The sheet's cells in bands of [`BAND_ROWS`] rows, in order.
pub fn bands(cells: &[Cell]) -> impl Iterator<Item = &[Cell]> {
    cells.chunks((COLUMNS * BAND_ROWS) as usize)
}

/// Writes `cells`' sheet to `path` and its bands beside it; returns how
/// many bands.
pub fn write_sheet(path: &Path, cells: &[Cell]) -> std::io::Result<usize> {
    let sheet = assemble(cells).ok_or_else(|| std::io::Error::other("no frames to put on a sheet"))?;
    write_png(path, &sheet)?;
    let mut n = 0;
    for band in bands(cells) {
        n += 1;
        write_png(&band_path(path, n), &assemble(band).expect("a band has cells"))?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(threshold: f64) -> Params {
        Params { threshold, tolerance: 0, clock: None }
    }

    fn times(cells: &[Cell]) -> Vec<u64> {
        cells.iter().map(|c| c.elapsed_ms).collect()
    }

    /// A textured picture, so a shift of it changes nearly every pixel.
    fn scene(width: u32, height: u32, offset_x: u32, offset_y: u32) -> Rgb {
        Rgb::from_fn(width, height, |x, y| {
            let (x, y) = (x + offset_x, y + offset_y);
            let band = ((y / 12) % 6) as u8;
            [
                band.saturating_mul(35),
                (x as u8).wrapping_mul(3).wrapping_add(band * 11),
                ((x / 9 + y / 7) % 5) as u8 * 50,
            ]
        })
    }

    #[test]
    fn regions_report_separate_bounds() {
        let before = Rgb::filled(64, 64, [0, 0, 0]);
        let mut after = before.clone();
        for y in 8..16 {
            for x in 8..16 {
                after.put(x, y, [255; 3]);
            }
        }
        for y in 40..48 {
            for x in 48..56 {
                after.put(x, y, [255; 3]);
            }
        }
        assert!((changed_pixel_ratio(&before, &after, 0) - 0.03125).abs() < f64::EPSILON);
        assert_eq!(
            changed_pixel_regions(&before, &after, DEFAULT_TOLERANCE),
            vec![[0.0, 0.0, 0.375, 0.375], [0.625, 0.5, 0.375, 0.375]]
        );
    }

    #[test]
    fn regions_cover_every_flyout_row_and_distant_change() {
        let before = Rgb::filled(1024, 512, [255; 3]);
        let mut after = before.clone();
        let mut changed = Vec::new();
        // A flyout's rows, and twelve changes far from it and each other.
        for (x, y) in (0..6)
            .map(|row| (16, 16 + row * 32))
            .chain((0..12).map(|i| (256 + (i % 6) * 112, 32 + (i / 6) * 200)))
        {
            for py in y..y + 8 {
                for px in x..x + 16 {
                    after.put(px, py, [0; 3]);
                    changed.push((px, py));
                }
            }
        }
        let regions = changed_pixel_regions(&before, &after, DEFAULT_TOLERANCE);
        assert_eq!(regions.len(), 13, "the flyout's rows are one region");
        for (x, y) in changed {
            let (x, y) = (x as f32 / 1024.0, y as f32 / 512.0);
            assert!(
                regions.iter().any(|[rx, ry, rw, rh]| x >= *rx && x < rx + rw && y >= *ry && y < ry + rh),
                "uncovered change at {x},{y}"
            );
        }
    }

    /// A sparse grid of panes on a dark ground, `offset` pixels to the
    /// right: 6 by 4 panes of 60 by 30, 100 and 80 apart, further apart
    /// than the regions' merge gap. `lit` says which panes are bright.
    fn pane_grid(offset: u32, lit: impl Fn(u32, u32) -> bool) -> Rgb {
        let mut frame = Rgb::filled(640, 360, [0; 3]);
        for row in 0..4 {
            for column in 0..6 {
                let color = if lit(column, row) { [230; 3] } else { [90; 3] };
                for y in 20 + row * 80..50 + row * 80 {
                    for x in 20 + column * 100 + offset..80 + column * 100 + offset {
                        frame.put(x, y, color);
                    }
                }
            }
        }
        frame
    }

    #[test]
    fn a_pan_over_a_grid_is_one_region() {
        // Each pane's leading and trailing edge is a strip of its own, 48
        // strips none within the merge gap of another: the comb.
        let before = pane_grid(0, |_, _| false);
        for offset in [2, 6, 12] {
            let panned = pane_grid(offset, |_, _| false);
            assert_eq!(
                changed_pixel_regions(&before, &panned, DEFAULT_TOLERANCE),
                vec![[0.0, 0.0, 1.0, 1.0]],
                "panned {offset} px"
            );
        }
    }

    #[test]
    fn panes_changing_in_place_keep_their_regions() {
        // Twelve panes across the grid lit at once, as the overlook
        // outlines the grounds: twelve things changed, not the camera.
        let before = pane_grid(0, |_, _| false);
        let lit = pane_grid(0, |column, row| (column + row) % 2 == 0);
        assert_eq!(changed_pixel_regions(&before, &lit, DEFAULT_TOLERANCE).len(), 12);
        // Two panes side by side reloading cover the frame and stay two.
        let mut halves = Rgb::filled(640, 360, [0; 3]);
        for y in 0..360 {
            for x in (0..300).chain(340..640) {
                halves.put(x, y, [200; 3]);
            }
        }
        assert_eq!(changed_pixel_regions(&Rgb::filled(640, 360, [0; 3]), &halves, 0).len(), 2);
    }

    #[test]
    fn tolerance_drops_codec_noise_from_ratio_and_regions() {
        let before = scene(320, 180, 0, 0);
        // Every channel of every pixel nudged by up to the tolerance, as a
        // VP8 round trip does to a picture that did not change.
        let mut noisy = before.clone();
        for (i, b) in noisy.data.iter_mut().enumerate() {
            let nudge = (i * 7919 % 17) as i16 - 8;
            *b = (*b as i16 + nudge).clamp(0, 255) as u8;
        }
        assert!(changed_pixel_ratio(&before, &noisy, 0) > 0.5);
        assert_eq!(changed_pixel_ratio(&before, &noisy, DEFAULT_TOLERANCE), 0.0);
        // The full frame's noise is wider, and so is the regions' tolerance.
        let mut wide = before.clone();
        for (i, b) in wide.data.iter_mut().enumerate() {
            let nudge = (i * 7919 % 65) as i16 - 32;
            *b = (*b as i16 + nudge).clamp(0, 255) as u8;
        }
        let params = Params::default();
        assert!(!changed_pixel_regions(&before, &wide, params.tolerance).is_empty());
        assert!(changed_pixel_regions(&before, &wide, params.region_tolerance()).is_empty());
    }

    #[test]
    fn a_small_region_is_tinted() {
        let mut cell = Rgb::filled(100, 100, [0; 3]);
        draw_changed_region(&mut cell, 10, 10, 20, 20, 100 * 100);
        assert_eq!(cell.pixel(10, 10), OUTLINE);
        assert_eq!(cell.pixel(20, 20), [29, 8, 8]);
        assert_eq!(cell.pixel(50, 50), [0; 3]);
    }

    #[test]
    fn selects_a_subtle_loading_panel_and_its_return() {
        let mut collector = Collector::new(Params::default());
        for (elapsed, color) in [(0, [226, 232, 240]), (120, [219, 234, 254]), (240, [226, 232, 240])] {
            collector.consider(Rgb::filled(640, 360, color), elapsed);
        }
        assert_eq!(collector.finish().len(), 3, "a subtle change is still a change");
    }

    #[test]
    fn preview_keeps_a_thin_change_between_sample_points() {
        let mut collector = Collector::new(exact(0.002));
        let mut source = Rgb::filled(1280, 720, [0; 3]);
        collector.consider(source.clone(), 0);
        // Sampling every fourth column would miss it.
        for y in 0..720 {
            source.put(1, y, [255; 3]);
        }
        collector.consider(source, 10);
        assert_eq!(collector.finish().len(), 2);
    }

    #[test]
    fn small_changes_accumulate_and_a_flash_is_kept_with_its_return() {
        let mut collector = Collector::new(exact(0.10));
        let base = Rgb::filled(100, 100, [0; 3]);
        collector.consider(base.clone(), 0);
        let mut changed = base.clone();
        for y in 0..5 {
            for x in 0..100 {
                changed.put(x, y, [255; 3]);
            }
        }
        collector.consider(changed.clone(), 10);
        for y in 5..12 {
            for x in 0..100 {
                changed.put(x, y, [255; 3]);
            }
        }
        collector.consider(changed, 20);
        collector.consider(Rgb::filled(100, 100, [255; 3]), 30);
        collector.consider(base, 40);
        let cells = collector.finish();
        assert_eq!(times(&cells), vec![0, 20, 30, 40]);
        assert!(cells.iter().all(|c| c.rendered.width == CELL_WIDTH), "selected cells are rendered");
    }

    #[test]
    fn a_scroll_burst_is_thinned() {
        let mut collector = Collector::new(exact(0.01));
        let mut last = None;
        for index in 0..=60u32 {
            let source = scene(100, 60, 0, index * 8);
            collector.consider(source.clone(), index as u64 * 16);
            last = Some(source);
        }
        // A held frame ends the burst and is still the last cell.
        collector.consider(last.unwrap(), 1_300);
        let t = times(&collector.finish());
        assert_eq!(t.first(), Some(&0));
        assert_eq!(t.last(), Some(&1_300));
        assert!(t.len() <= BURST_FRAMES + 1, "{t:?}");
        assert!(
            t.iter().filter(|&&t| t > 0 && t < 960).count() >= 3,
            "the middle of the scroll is kept: {t:?}"
        );
    }

    #[test]
    fn a_camera_pan_is_a_few_cells() {
        // Still for a second, a two-second pan at 30 fps that moves every
        // pixel, then still again, the way a drag on the ground films.
        let mut collector = Collector::new(Params::default());
        let mut ms = 0;
        let frame = |collector: &mut Collector, offset: u32, ms: &mut u64| {
            collector.consider(scene(320, 180, offset, 0), *ms);
            *ms += 33;
        };
        for _ in 0..30 {
            frame(&mut collector, 0, &mut ms);
        }
        let pan_start = ms;
        for step in 1..=60 {
            frame(&mut collector, step * 6, &mut ms);
        }
        let pan_end = ms;
        for _ in 0..30 {
            frame(&mut collector, 360, &mut ms);
        }
        let t = times(&collector.finish());
        let during = t.iter().filter(|&&t| t >= pan_start && t < pan_end).count();
        assert_eq!(t.first(), Some(&0));
        assert_eq!(t.last(), Some(&(ms - 33)), "the held frame after the pan is the last cell");
        assert!(during <= BURST_FRAMES, "60 frames of pan thin to at most {BURST_FRAMES}: {t:?}");
        assert!(during >= 3, "the pan is still shown: {t:?}");
        assert!(t.len() <= BURST_FRAMES + 2, "{t:?}");
    }

    #[test]
    fn a_pointer_alone_selects_nothing() {
        let mut collector = Collector::new(Params::default());
        let still = scene(640, 360, 0, 0);
        for i in 0..60u32 {
            let mut frame = still.clone();
            // An 8-pixel pointer crossing the picture.
            for y in 100..108 {
                for x in (i * 10)..(i * 10 + 8) {
                    frame.put(x, y, [255; 3]);
                }
            }
            collector.consider(frame, i as u64 * 33);
        }
        assert_eq!(times(&collector.finish()), vec![0, 59 * 33]);
    }

    #[test]
    fn cells_are_rendered_as_they_are_committed() {
        let mut collector = Collector::new(exact(0.01));
        collector.consider(Rgb::filled(100, 60, [0; 3]), 0);
        collector.consider(Rgb::filled(100, 60, [255; 3]), 300);
        assert_eq!(collector.selected.len(), 1);
        assert_eq!(collector.selected[0].elapsed_ms, 0);
        assert_eq!(collector.selected[0].rendered.width, CELL_WIDTH);
        assert_eq!(collector.pending.len(), 1);
    }

    #[test]
    fn an_exact_duplicate_moves_the_last_frame_on_without_reselecting() {
        let mut collector = Collector::new(Params::default());
        let frame = Rgb::filled(100, 50, [0; 3]);
        collector.consider(frame.clone(), 10);
        collector.consider(frame, 900);
        assert_eq!(collector.latest.as_ref().unwrap().elapsed_ms, 900);
        let cells = collector.finish();
        assert_eq!(times(&cells), vec![10, 900]);
    }

    #[test]
    fn the_sheet_is_four_columns_of_labelled_cells() {
        let mut collector = Collector::new(exact(0.05));
        for (i, color) in
            [[0, 0, 0], [255, 255, 255], [0, 0, 255], [255, 0, 0], [0, 255, 0]].into_iter().enumerate()
        {
            collector.consider(Rgb::filled(160, 90, color), i as u64 * 1000);
        }
        let cells = collector.finish();
        assert_eq!(cells.len(), 5);
        let sheet = assemble(&cells).unwrap();
        let cell_height = 360 + LABEL_HEIGHT;
        assert_eq!(sheet.dimensions(), (GAP + 4 * (CELL_WIDTH + GAP), GAP + 2 * (cell_height + GAP)));
        // The first cell has nothing to differ from: black, untinted.
        assert_eq!(sheet.pixel(GAP + 300, GAP + LABEL_HEIGHT + 100), [0; 3]);
        let label = (0..LABEL_HEIGHT).flat_map(|y| (0..120).map(move |x| (x, y)));
        assert!(label.clone().any(|(x, y)| sheet.pixel(GAP + x, GAP + y) == [255; 3]), "the label is drawn");
        // The second changed everywhere: outlined at its edge, not tinted.
        let second = GAP + CELL_WIDTH + GAP;
        assert_eq!(sheet.pixel(second, GAP + LABEL_HEIGHT + 100), OUTLINE);
        assert_eq!(sheet.pixel(second + 300, GAP + LABEL_HEIGHT + 100), [255; 3]);
    }

    #[test]
    fn labels_are_take_seconds() {
        assert_eq!(format_seconds(0), "0.00 s");
        assert_eq!(format_seconds(12_437), "12.43 s");
        assert_eq!(format_seconds(192_300), "192.30 s");
    }

    #[test]
    fn with_a_clock_labels_are_times_of_day() {
        let at = |h: u64, m: u64, s: u64, ms: u64| ((h * 60 + m) * 60 + s) * 1000 + ms;
        assert_eq!(format_clock(at(18, 42, 7, 300), 0), "18:42:07.30");
        assert_eq!(format_clock(at(18, 42, 7, 300), 65_437), "18:43:12.73");
        assert_eq!(format_clock(at(23, 59, 59, 0), 2_000), "00:00:01.00", "wraps at midnight");
        let clock = Params { clock: Some(at(9, 5, 0, 0)), ..Params::default() };
        assert_eq!(cell_label(clock, 1_500), "09:05:01.50");
        assert_eq!(cell_label(Params::default(), 1_500), "1.50 s");
        assert!(
            "0123456789:.".chars().all(|c| glyph_rows(c) != [0; 7]),
            "every character of a time is drawn"
        );
    }

    #[test]
    fn the_sheet_goes_beside_the_take() {
        assert_eq!(
            sheet_path(Path::new("/v/20261103-082502-shards.mkv")),
            Path::new("/v/20261103-082502-shards.contact-sheet.png")
        );
    }

    #[test]
    fn a_band_is_four_rows_and_the_last_takes_the_rest() {
        let mut collector = Collector::new(exact(0.05));
        for i in 0..18u8 {
            collector.consider(Rgb::filled(160, 90, [i.wrapping_mul(37), 255 - i, i]), i as u64 * 1000);
        }
        let cells = collector.finish();
        assert_eq!(cells.len(), 18);
        let bands: Vec<&[Cell]> = bands(&cells).collect();
        assert_eq!(bands.iter().map(|b| b.len()).collect::<Vec<_>>(), vec![16, 2]);
        assert_eq!(bands[1][0].elapsed_ms, 16_000);
        let cell_height = 360 + LABEL_HEIGHT;
        assert_eq!(
            assemble(bands[0]).unwrap().dimensions(),
            (GAP + 4 * (CELL_WIDTH + GAP), GAP + BAND_ROWS * (cell_height + GAP))
        );
    }

    #[test]
    fn bands_go_beside_the_whole_sheet() {
        let sheet = sheet_path(Path::new("/v/20261105-160428-world-main.mkv"));
        assert_eq!(band_path(&sheet, 2), Path::new("/v/20261105-160428-world-main.contact-sheet.band2.png"));
        assert_eq!(
            band_path(&piece_path(&sheet, 3), 1),
            Path::new("/v/20261105-160428-world-main.contact-sheet.3.band1.png")
        );
    }

    #[test]
    fn a_piece_goes_beside_the_whole_sheet() {
        let sheet = sheet_path(Path::new("/v/compilation-v0.mp4"));
        assert_eq!(piece_path(&sheet, 3), Path::new("/v/compilation-v0.contact-sheet.3.png"));
        assert_eq!(piece_path(Path::new("out.png"), 1), Path::new("out.1.png"));
    }

    #[test]
    fn a_full_sheet_says_from_when() {
        let mut collector = Collector::new(exact(0.5));
        // A flip every 300 ms, past any burst window: each one a cell.
        for i in 0..120u64 {
            collector.consider(Rgb::filled(16, 9, [(i % 2) as u8 * 255; 3]), i * 300);
        }
        let (cells, full_at) = collector.finish_with_overflow();
        assert_eq!(cells.len(), MAX_CELLS);
        assert_eq!(full_at, Some(99 * 300), "the 100th change found the sheet full");
        assert_eq!(
            cells.last().map(|c| c.elapsed_ms),
            Some(119 * 300),
            "the last frame is still the last cell"
        );
        let mut roomy = Collector::new(exact(0.5));
        roomy.consider(Rgb::filled(16, 9, [0; 3]), 0);
        assert_eq!(roomy.finish_with_overflow().1, None);
    }

    #[test]
    fn a_downscale_averages() {
        let mut source = Rgb::filled(4, 2, [0; 3]);
        source.put(0, 0, [200; 3]);
        source.put(1, 1, [100; 3]);
        assert_eq!(source.resized(2, 1).data, vec![75, 75, 75, 0, 0, 0]);
        assert_eq!(source.resized(8, 4).pixel(1, 1), [200; 3], "an upscale repeats");
    }
}

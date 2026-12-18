//! `vdiff <take.mkv> [--out PATH] [--threshold F] [--tolerance N]
//! [--split S,S,..] [--from S] [--to S] [--clock HH:MM:SS.fff]`: the take's contact sheet ([`vdiff`]),
//! written to `<take>.contact-sheet.png` beside it unless `--out` says
//! where. Prints the sheet's path and its cell count, and when the sheet
//! filled up, the take-second from which changes are not on it.
//!
//! `--split` is for a film made of pieces (a compilation, a cut of
//! several takes). A long film fits its 100 cells only at a threshold
//! that hides a quiet piece entirely: compilation-v0's three minutes
//! needed 12%, and at 12% a piece whose replies are 2-4% of the picture
//! is its first and last frame. So with the take-seconds where pieces
//! start, the sheet is written as before at `--threshold`, and each piece
//! also gets a sheet of its own, `<take>.contact-sheet.<n>.png` from 1,
//! at the default threshold, which is what one take was tuned on. The
//! pieces come from the same decode, and their cells keep the film's
//! take-seconds, so a cell on a piece's sheet and one on the whole sheet
//! name the same moment. `--tolerance` applies to both.
//!
//! `--from` and `--to` keep the sheet to that span of the take, in
//! take-seconds; a cell's label is still its time in the whole take. The
//! frame on screen when the span opens is its first cell even when it
//! came before: a screen recording has no frame while nothing changes, so
//! the last one before `--from` is what was showing at it.
//!
//! `--clock` is the time of day of the film's first frame. With it each
//! cell is labelled with the time of day it shows instead of its
//! take-second: void cuts a sheet for a sentence out of a film that runs
//! all day, and its log says when the sentence was spoken, not how far
//! into a cut.
//!
//! Post-hoc over the file: `ffmpeg` decodes every frame once
//! (`-fps_mode passthrough`, so none is dropped or repeated) to raw RGB on
//! stdout, and `showinfo` prints each one's pts on stderr, which labels
//! the cell. The take-second is the pts less the first frame's, which for
//! the recorder's mkv is the pts itself.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;

use vdiff::{piece_path, sheet_path, write_sheet, Cell, Collector, Params, Rgb, DEFAULT_THRESHOLD};

const USAGE: &str =
    "usage: vdiff <take.mkv> [--out PATH] [--threshold 0..1] [--tolerance 0..255] [--split SECONDS,..] [--from S] [--to S] [--clock HH:MM:SS.fff]";

struct Args {
    take: PathBuf,
    out: PathBuf,
    params: Params,
    /// The take-ms where each piece after the first starts, ascending.
    split: Vec<u64>,
    /// The take-ms the sheet starts and ends at, when not the take's.
    from: Option<u64>,
    to: Option<u64>,
}

/// Which of a take's frames a sheet held to `--from` and `--to` is made
/// of. `T` is the frame; a test gives it a number.
struct Span<T> {
    from: Option<u64>,
    to: Option<u64>,
    /// The latest frame before `from`: what is on screen when the span
    /// opens, until a frame says otherwise.
    before: Option<(T, u64)>,
    kept: u64,
}

impl<T> Span<T> {
    fn new(from: Option<u64>, to: Option<u64>) -> Span<T> {
        Span { from, to, before: None, kept: 0 }
    }

    /// The frames to put to the collector now that `frame` came,
    /// `elapsed_ms` into the take: none, it, or the one held from before
    /// the span and then it.
    fn admit(&mut self, frame: T, elapsed_ms: u64) -> Vec<(T, u64)> {
        if self.from.is_some_and(|from| elapsed_ms < from) {
            self.before = Some((frame, elapsed_ms));
            return Vec::new();
        }
        if self.to.is_some_and(|to| elapsed_ms > to) {
            return Vec::new();
        }
        // A frame on `from` itself is what was showing; the held one was not.
        let held = self.before.take().filter(|_| self.from != Some(elapsed_ms));
        let out: Vec<_> = held.into_iter().chain([(frame, elapsed_ms)]).collect();
        self.kept += out.len() as u64;
        out
    }

    /// At the take's end: the held frame, when no frame came in the span,
    /// since it is what was on screen all through it.
    fn finish(&mut self) -> Option<(T, u64)> {
        let last = self.before.take().filter(|_| self.kept == 0);
        self.kept += last.is_some() as u64;
        last
    }
}

/// `12.5`: a take-second, as milliseconds.
fn parse_second(name: &str, v: &str) -> Result<u64, String> {
    v.trim()
        .parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(|s| (s * 1000.0).round() as u64)
        .ok_or(format!("{name} {v}: a take-second, 0 or more"))
}

/// `20.5,55.3`: take-seconds, each after the last, as milliseconds.
fn parse_split(v: &str) -> Result<Vec<u64>, String> {
    let mut split = Vec::new();
    for part in v.split(',') {
        let ms = part
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| (s * 1000.0).round() as u64)
            .ok_or(format!("--split {v}: {part:?} is not a take-second after 0"))?;
        if split.last().is_some_and(|&last| ms <= last) {
            return Err(format!("--split {v}: each second comes after the one before"));
        }
        split.push(ms);
    }
    Ok(split)
}

/// `18:42:07.3` (or `18:42:07`, `18:42`): a time of day, as ms after midnight.
fn parse_clock(v: &str) -> Result<u64, String> {
    let bad = || format!("--clock {v}: a time of day, HH:MM:SS.fff");
    let mut parts = v.trim().split(':');
    let (h, m) = (parts.next().ok_or_else(bad)?, parts.next().ok_or_else(bad)?);
    let s = parts.next().unwrap_or("0");
    if parts.next().is_some() {
        return Err(bad());
    }
    let h: u64 = h.parse().ok().filter(|h| *h < 24).ok_or_else(bad)?;
    let m: u64 = m.parse().ok().filter(|m| *m < 60).ok_or_else(bad)?;
    let s: f64 = s.parse().ok().filter(|s: &f64| (0.0..60.0).contains(s)).ok_or_else(bad)?;
    Ok((h * 3600 + m * 60) * 1000 + (s * 1000.0).round() as u64)
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut take = None;
    let mut out = None;
    let mut params = Params::default();
    let mut split = Vec::new();
    let (mut from, mut to) = (None, None);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} takes a value"));
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--threshold" => {
                let v = value("--threshold")?;
                params.threshold = v
                    .parse::<f64>()
                    .ok()
                    .filter(|t| (0.0..=1.0).contains(t))
                    .ok_or(format!("--threshold {v}: a share of the picture, 0 to 1"))?;
            }
            "--tolerance" => {
                let v = value("--tolerance")?;
                params.tolerance =
                    v.parse().map_err(|_| format!("--tolerance {v}: a channel step, 0 to 255"))?;
            }
            "--split" => split = parse_split(&value("--split")?)?,
            "--from" => from = Some(parse_second("--from", &value("--from")?)?),
            "--to" => to = Some(parse_second("--to", &value("--to")?)?),
            "--clock" => params.clock = Some(parse_clock(&value("--clock")?)?),
            "-h" | "--help" => return Err(USAGE.into()),
            _ if arg.starts_with("--") => return Err(format!("{arg}: not a flag sheet takes\n{USAGE}")),
            _ if take.is_none() => take = Some(PathBuf::from(arg)),
            _ => return Err(format!("{arg}: one take at a time\n{USAGE}")),
        }
    }
    let take = take.ok_or(USAGE.to_string())?;
    let out = out.unwrap_or_else(|| sheet_path(&take));
    if let (Some(f), Some(t)) = (from, to) {
        if t <= f {
            return Err(format!("--to comes after --from\n{USAGE}"));
        }
    }
    Ok(Args { take, out, params, split, from, to })
}

/// The first video stream's width and height.
fn size(take: &Path) -> Result<(u32, u32), String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0",
        ])
        .arg(take)
        .output()
        .map_err(|e| format!("ffprobe: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split(',').map(|p| p.parse::<u32>());
    match (parts.next(), parts.next()) {
        (Some(Ok(w)), Some(Ok(h))) if w > 0 && h > 0 => Ok((w, h)),
        _ => Err(format!(
            "ffprobe found no video stream in {}: {}",
            take.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// The `pts_time:` of a `showinfo` frame line.
fn pts_time(line: &str) -> Option<f64> {
    if !line.contains("Parsed_showinfo") {
        return None;
    }
    line.split_whitespace().find_map(|w| w.strip_prefix("pts_time:")).and_then(|v| v.parse().ok())
}

/// A written sheet: its path, cell count, how many bands it was also
/// written in, and when it filled up.
struct Written {
    path: PathBuf,
    cells: usize,
    bands: usize,
    full_at: Option<u64>,
}

fn write(path: PathBuf, (cells, full_at): (Vec<Cell>, Option<u64>)) -> Result<Written, String> {
    let bands = write_sheet(&path, &cells).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Written { path, cells: cells.len(), bands, full_at })
}

fn run(args: Args) -> Result<Vec<Written>, String> {
    let (width, height) = size(&args.take)?;
    let mut child = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostdin", "-loglevel", "info", "-i"])
        .arg(&args.take)
        .args(["-an", "-sn", "-map", "0:v:0", "-fps_mode", "passthrough", "-vf", "showinfo"])
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    // stderr is drained on its own thread so ffmpeg never blocks on it;
    // the pts go over a channel in frame order, the rest is kept for the
    // error.
    let (pts_tx, pts_rx) = mpsc::channel::<f64>();
    let errors = std::thread::spawn(move || {
        let mut rest = Vec::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            match pts_time(&line) {
                Some(t) => {
                    let _ = pts_tx.send(t);
                }
                None if !line.contains("Parsed_showinfo") => rest.push(line),
                None => {}
            }
        }
        rest
    });

    let mut collector = Collector::new(args.params);
    let piece_params = Params { threshold: DEFAULT_THRESHOLD, ..args.params };
    // The piece the frames are in (0 before the first split) and its
    // collector, once it has a frame.
    let mut piece: Option<(usize, Collector)> = None;
    let mut written = Vec::new();
    let frame_bytes = width as usize * height as usize * 3;
    let mut first = None;
    let mut frames = 0u64;
    let mut span = Span::new(args.from, args.to);
    loop {
        let mut data = vec![0u8; frame_bytes];
        match stdout.read_exact(&mut data) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("reading ffmpeg's frames: {e}")),
        }
        let pts = pts_rx.recv().map_err(|_| format!("ffmpeg gave frame {frames} no pts"))?;
        let start = *first.get_or_insert(pts);
        let elapsed_ms = ((pts - start).max(0.0) * 1000.0).round() as u64;
        frames += 1;
        for (frame, elapsed_ms) in span.admit(Rgb::new(width, height, data), elapsed_ms) {
            if !args.split.is_empty() {
                let index = args.split.iter().take_while(|&&start| elapsed_ms >= start).count();
                if piece.as_ref().is_none_or(|(current, _)| *current != index) {
                    if let Some((done, pieces)) = piece.take() {
                        written.push(write(piece_path(&args.out, done + 1), pieces.finish_with_overflow())?);
                    }
                    piece = Some((index, Collector::new(piece_params)));
                }
                piece.as_mut().expect("just set").1.consider(frame.clone(), elapsed_ms);
            }
            collector.consider(frame, elapsed_ms);
        }
    }
    let status = child.wait().map_err(|e| format!("ffmpeg: {e}"))?;
    let rest = errors.join().unwrap_or_default();
    if let Some((frame, ms)) = span.finish() {
        collector.consider(frame, ms);
    }
    if status.success() && frames > 0 && span.kept == 0 {
        return Err(format!("{} has no frames from --from to --to", args.take.display()));
    }
    if !status.success() || frames == 0 {
        let tail = rest.iter().rev().take(8).rev().cloned().collect::<Vec<_>>().join("\n");
        return Err(format!("ffmpeg decoded {frames} frames of {} ({status}):\n{tail}", args.take.display()));
    }
    if let Some((done, pieces)) = piece.take() {
        written.push(write(piece_path(&args.out, done + 1), pieces.finish_with_overflow())?);
    }
    written.insert(0, write(args.out.clone(), collector.finish_with_overflow())?);
    if !args.split.is_empty() && written.len() < args.split.len() + 2 {
        let missing: Vec<String> = (1..=args.split.len() + 1)
            .filter(|n| !written.iter().any(|w| w.path == piece_path(&args.out, *n)))
            .map(|n| n.to_string())
            .collect();
        return Err(format!(
            "pieces {} have no frames: a --split second is past the film's end or two share a frame",
            missing.join(", ")
        ));
    }
    Ok(written)
}

/// `out.png 41 cells in 3 bands`, and `, full at 63.20 s` when changes
/// were left off.
fn report(written: &Written) -> String {
    let mut line = format!("{} {} cells in {} bands", written.path.display(), written.cells, written.bands);
    if let Some(ms) = written.full_at {
        line += &format!(", full at {}.{:02} s", ms / 1000, (ms % 1000) / 10);
    }
    line
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(written) => {
            for w in &written {
                println!("{}", report(w));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("vdiff: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        parse(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn flags() {
        let a = args(&["t.mkv"]).unwrap();
        assert_eq!(a.out, PathBuf::from("t.contact-sheet.png"));
        assert_eq!(a.params, Params::default());
        let a = args(&["--threshold", "0.1", "t.mkv", "--out", "x.png", "--tolerance", "12"]).unwrap();
        assert_eq!((a.take, a.out), (PathBuf::from("t.mkv"), PathBuf::from("x.png")));
        assert_eq!(a.params, Params { threshold: 0.1, tolerance: 12, clock: None });
        assert!(args(&[]).is_err());
        assert!(args(&["t.mkv", "--threshold", "2"]).is_err());
        assert!(args(&["t.mkv", "--tolerance", "300"]).is_err());
        assert!(args(&["a.mkv", "b.mkv"]).is_err());
        assert!(a.split.is_empty());
        let a = args(&["t.mkv", "--split", "20.5, 55.301,94.868"]).unwrap();
        assert_eq!(a.split, vec![20_500, 55_301, 94_868]);
        assert!(args(&["t.mkv", "--split", "20,10"]).is_err(), "out of order");
        assert!(args(&["t.mkv", "--split", "0"]).is_err(), "the first piece starts at 0 anyway");
        assert!(args(&["t.mkv", "--split", "a"]).is_err());
        let a = args(&["t.mkv", "--clock", "18:42:07.305"]).unwrap();
        assert_eq!(a.params.clock, Some(((18 * 60 + 42) * 60 + 7) * 1000 + 305));
        assert_eq!(args(&["t.mkv", "--clock", "09:05"]).unwrap().params.clock, Some((9 * 60 + 5) * 60_000));
        for bad in ["24:00:00", "12:60", "12:00:60", "noon", "1:2:3:4", "12"] {
            assert!(args(&["t.mkv", "--clock", bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_span_opens_on_the_frame_then_showing() {
        let run = |from, to, at: &[u64]| {
            let mut span = Span::new(from, to);
            let mut kept: Vec<u64> = at.iter().flat_map(|&ms| span.admit(ms, ms)).map(|(f, _)| f).collect();
            kept.extend(span.finish().map(|(f, _)| f));
            kept
        };
        let at = [0, 1_000, 4_000, 9_000, 12_000];
        assert_eq!(run(None, None, &at), at);
        assert_eq!(run(Some(5_000), Some(10_000), &at), [4_000, 9_000], "4 s was on screen at 5 s");
        assert_eq!(run(Some(4_000), None, &at), [4_000, 9_000, 12_000], "nothing held when one lands on it");
        assert_eq!(run(Some(13_000), Some(20_000), &at), [12_000], "after the last frame, the last frame");
        assert_eq!(run(Some(10_000), Some(11_000), &at), [9_000], "a still span is the frame that held it");
        assert!(run(None, Some(500), &[1_000]).is_empty(), "nothing on screen yet");
        assert!(args(&["t.mkv", "--from", "3", "--to", "2"]).is_err());
        let a = args(&["t.mkv", "--from", "1.5", "--to", "70"]).unwrap();
        assert_eq!((a.from, a.to), (Some(1_500), Some(70_000)));
    }

    #[test]
    fn a_full_sheet_is_reported() {
        let w = Written { path: PathBuf::from("s.png"), cells: 100, bands: 7, full_at: Some(63_204) };
        assert_eq!(report(&w), "s.png 100 cells in 7 bands, full at 63.20 s");
        assert_eq!(report(&Written { full_at: None, ..w }), "s.png 100 cells in 7 bands");
    }

    #[test]
    fn showinfo_lines() {
        let line =
            "[Parsed_showinfo_0 @ 0x55d] n:  12 pts:    400 pts_time:0.4     duration:   33 fmt:yuv420p";
        assert_eq!(pts_time(line), Some(0.4));
        assert_eq!(pts_time("[Parsed_showinfo_0 @ 0x55d] config in time_base: 1/1000"), None);
        assert_eq!(pts_time("frame=  10 fps=0.0 q=-0.0 size=..."), None);
    }
}

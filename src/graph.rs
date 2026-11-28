//! Terminal chart: a stacked area of lines per language over time, each
//! language in its own color, drawn with
//! eighth-block characters (8 vertical steps per cell, with the foreground
//! and background colors carrying two bands per cell), plus a legend with
//! per-language sparklines and a summary line.

use crate::term::{self, Paint, Rgb};
use crate::{Series, fmt_int, lang};
use std::io::{self, Write};

pub struct Labels {
    pub repo: String,
    pub rev: String,
}

/// Fallback hues for languages without a color of their own (or whose color
/// clashes with one already on the chart).
const PALETTE: [Rgb; 8] = [
    Rgb(0x7a, 0xa2, 0xf7), // blue
    Rgb(0xe0, 0xaf, 0x68), // amber
    Rgb(0x9e, 0xce, 0x6a), // green
    Rgb(0xf7, 0x76, 0x8e), // rose
    Rgb(0xbb, 0x9a, 0xf7), // violet
    Rgb(0x2a, 0xc3, 0xde), // cyan
    Rgb(0xff, 0x9e, 0x64), // orange
    Rgb(0x73, 0xda, 0xca), // teal
];
const OTHER: Rgb = Rgb(0x6b, 0x72, 0x80);
const AXIS: &str = "2"; // dim
const LOWER: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const SHADES: [char; 4] = ['█', '▓', '▒', '░'];

struct Band {
    name: String,
    color: Rgb,
    /// value per commit
    values: Vec<u64>,
}

pub fn render(
    mut out: impl Write,
    s: &Series,
    labels: &Labels,
    top: usize,
    color: bool,
) -> io::Result<()> {
    let n = s.commits.len();
    let paint = Paint {
        on: color,
        truecolor: term::truecolor(),
    };
    if n == 0 {
        return writeln!(out, "No commits found.");
    }
    let totals: Vec<u64> = (0..n).map(|i| s.total(i)).collect();
    if totals.iter().all(|&t| t == 0) {
        return writeln!(
            out,
            "No countable source files in {} commits.",
            fmt_int(n as i64)
        );
    }

    // without color, bands are told apart by four shades: three languages + Other
    let bands = make_bands(s, if color { top.max(1) } else { top.clamp(1, 3) });
    let (cols, rows) = term::size();

    // monotone timestamps so the x axis never runs backwards
    let mut times: Vec<i64> = s.commits.iter().map(|c| c.time).collect();
    for i in 1..n {
        times[i] = times[i].max(times[i - 1]);
    }
    let (t0, t1) = (times[0], times[n - 1]);

    let peak = *totals.iter().max().unwrap();
    let (ytick, ymax) = y_scale(peak as f64);
    let ylabels: Vec<String> = (0..=((ymax / ytick).floor() as usize))
        .map(|i| short(i as f64 * ytick))
        .collect();
    let ylab_w = ylabels.iter().map(|l| term::width(l)).max().unwrap_or(1);

    let legend_rows = bands.len();
    let height = rows.saturating_sub(legend_rows + 7).clamp(6, 22);
    let width = cols.saturating_sub(ylab_w + 4).clamp(16, 400);

    // which commit each column shows (the last one at or before its time)
    let pick: Vec<usize> = (0..width)
        .map(|c| {
            if t1 > t0 {
                let t = t0 as f64 + (t1 - t0) as f64 * (c + 1) as f64 / width as f64;
                times
                    .partition_point(|&x| (x as f64) <= t)
                    .saturating_sub(1)
            } else {
                ((c + 1) * n / width).saturating_sub(1).min(n - 1)
            }
        })
        .collect();

    let mut buf = String::new();

    // header
    buf.push('\n');
    buf.push_str("  ");
    paint.raw(&mut buf, "1");
    buf.push_str(&labels.repo);
    paint.reset(&mut buf);
    paint.raw(&mut buf, AXIS);
    buf.push_str(&format!(
        "  {} · {} commits · {} lines · {} → {}",
        labels.rev,
        fmt_int(n as i64),
        fmt_int(totals[n - 1] as i64),
        term::date(s.commits[0].time),
        term::date(s.commits[n - 1].time)
    ));
    paint.reset(&mut buf);
    buf.push_str("\n\n");

    // chart body
    let unit = ymax / (height * 8) as f64;
    let mut tick_rows = vec![None; height];
    for (i, l) in ylabels.iter().enumerate().skip(1) {
        let v = i as f64 * ytick;
        let r = height as i64 - (v / ymax * height as f64).round() as i64;
        if (0..height as i64).contains(&r) {
            tick_rows[r as usize] = Some(l.clone());
        }
    }
    let bounds: Vec<Vec<i64>> = pick
        .iter()
        .map(|&i| {
            let mut acc = 0u64;
            let mut b = Vec::with_capacity(bands.len() + 1);
            b.push(0);
            for band in &bands {
                acc += band.values[i];
                b.push((acc as f64 / unit).round() as i64);
            }
            b
        })
        .collect();

    for r in 0..height {
        let label = tick_rows[r].as_deref().unwrap_or("");
        buf.push_str(&format!(" {label:>ylab_w$} "));
        paint.raw(&mut buf, AXIS);
        buf.push(if tick_rows[r].is_some() { '┤' } else { '│' });
        paint.reset(&mut buf);
        let lo = ((height - 1 - r) * 8) as i64;
        let mut last: Option<(Option<Rgb>, Option<Rgb>)> = None;
        for b in &bounds {
            let band_at = |pos: i64| -> Option<usize> {
                (0..bands.len()).find(|&k| b[k] <= pos && pos < b[k + 1])
            };
            let bottom = band_at(lo);
            let top = band_at(lo + 7);
            let (ch, fg, bg) = if !color {
                match bottom {
                    None => (' ', None, None),
                    Some(k) if top.is_none() => {
                        let fill = (b[bands.len()] - lo).clamp(0, 8) as usize;
                        (if k == 0 { LOWER[fill] } else { SHADES[k % 4] }, None, None)
                    }
                    Some(_) => (SHADES[band_at(lo + 4).unwrap_or(0) % 4], None, None),
                }
            } else {
                match (bottom, top) {
                    (None, _) => (' ', None, None),
                    (Some(k), Some(t)) if k == t => ('█', Some(bands[k].color), None),
                    (Some(k), t) => {
                        let fill = (b[k + 1] - lo).clamp(1, 7) as usize;
                        (LOWER[fill], Some(bands[k].color), t.map(|t| bands[t].color))
                    }
                }
            };
            if last != Some((fg, bg)) {
                paint.reset(&mut buf);
                if let Some(c) = fg {
                    paint.fg(&mut buf, c);
                }
                if let Some(c) = bg {
                    paint.bg(&mut buf, c);
                }
                last = Some((fg, bg));
            }
            buf.push(ch);
        }
        paint.reset(&mut buf);
        buf.push('\n');
    }

    // x axis
    let ticks = x_ticks(t0, t1, width, n);
    buf.push_str(&format!(" {:>ylab_w$} ", ylabels[0]));
    paint.raw(&mut buf, AXIS);
    let mut axis: Vec<char> = vec!['─'; width];
    for (c, _) in &ticks {
        axis[*c] = '┬';
    }
    buf.push('└');
    buf.extend(axis);
    buf.push('\n');
    let mut line: Vec<char> = vec![' '; width + 8];
    let mut free_from = 0;
    for (c, text) in &ticks {
        let start = c.saturating_sub(term::width(text) / 2).max(free_from);
        if start + term::width(text) > line.len() {
            continue;
        }
        for (k, ch) in text.chars().enumerate() {
            line[start + k] = ch;
        }
        free_from = start + term::width(text) + 2;
    }
    buf.push_str(&" ".repeat(ylab_w + 3));
    buf.push_str(line.iter().collect::<String>().trim_end());
    paint.reset(&mut buf);
    buf.push_str("\n\n");

    // legend
    let last = n - 1;
    let now_total = totals[last].max(1);
    let name_w = bands
        .iter()
        .map(|b| term::width(&b.name))
        .max()
        .unwrap_or(4);
    let num_w = bands
        .iter()
        .map(|b| fmt_int(b.values[last] as i64).len())
        .max()
        .unwrap_or(1);
    let spark_w = cols.saturating_sub(name_w + num_w + 22).clamp(8, 32);
    for band in bands.iter().rev() {
        buf.push_str("  ");
        paint.fg(&mut buf, band.color);
        buf.push_str(if color { "■" } else { "" });
        paint.reset(&mut buf);
        if !color {
            let k = bands.iter().position(|b| b.name == band.name).unwrap_or(0);
            buf.push(SHADES[k % 4]);
        }
        let v = band.values[last];
        let pct = v as f64 * 100.0 / now_total as f64;
        buf.push_str(&format!(
            " {:<name_w$}  {:>num_w$}  ",
            band.name,
            fmt_int(v as i64)
        ));
        paint.raw(&mut buf, AXIS);
        buf.push_str(&format!("{:>5.1}%", pct));
        paint.reset(&mut buf);
        buf.push_str("  ");
        paint.fg(&mut buf, band.color);
        buf.push_str(&sparkline(&band.values, &times, spark_w));
        paint.reset(&mut buf);
        buf.push('\n');
    }

    out.write_all(buf.as_bytes())?;
    out.flush()
}

/// Top languages by current size (largest first, drawn at the bottom), with
/// the rest folded into "Other".
fn make_bands(s: &Series, top: usize) -> Vec<Band> {
    let n = s.commits.len();
    let w = s.langs.len();
    let last = s.row(n - 1);
    let mut peak = vec![0u64; w];
    for i in 0..n {
        for (j, &v) in s.row(i).iter().enumerate() {
            peak[j] = peak[j].max(v);
        }
    }
    let mut order: Vec<usize> = (0..w).filter(|&j| peak[j] > 0).collect();
    order.sort_by(|&a, &b| last[b].cmp(&last[a]).then(peak[b].cmp(&peak[a])));
    // languages that are gone by the last commit never get their own band
    let alive = order.iter().take_while(|&&j| last[j] > 0).count();
    let shown = if order.len() <= top + 1 && alive == order.len() {
        order.len()
    } else {
        alive.min(top)
    };
    let mut bands: Vec<Band> = order[..shown]
        .iter()
        .map(|&j| Band {
            name: lang::name(s.langs[j]).to_string(),
            color: OTHER,
            values: (0..n).map(|i| s.row(i)[j]).collect(),
        })
        .collect();
    assign_colors(&mut bands);
    if shown < order.len() {
        let rest = &order[shown..];
        bands.push(Band {
            name: format!("Other ({})", rest.len()),
            color: OTHER,
            values: (0..n)
                .map(|i| rest.iter().map(|&j| s.row(i)[j]).sum())
                .collect(),
        });
    }
    bands
}

/// Each language's own color; when it would look too much like a band already
/// shown (or the Other gray), the next free fallback hue is used instead.
fn assign_colors(bands: &mut [Band]) {
    let close = |a: Rgb, b: Rgb| {
        let d = |x: u8, y: u8| (x as i32 - y as i32).pow(2);
        d(a.0, b.0) + d(a.1, b.1) + d(a.2, b.2) < 55 * 55
    };
    let mut used: Vec<Rgb> = vec![OTHER];
    for band in bands.iter_mut() {
        let own = language_color(&band.name);
        let color = own
            .filter(|&c| !used.iter().any(|&u| close(u, c)))
            .or_else(|| PALETTE.iter().copied().find(|&c| !used.iter().any(|&u| close(u, c))))
            .unwrap_or(PALETTE[used.len() % PALETTE.len()]);
        used.push(color);
        band.color = color;
    }
}

fn language_color(name: &str) -> Option<Rgb> {
    let hex = match name {
        "Rust" => 0xdea584,
        "C" => 0x8b9be0,
        "C Header" => 0xb4bcef,
        "C++" => 0xf06b9c,
        "C++ Header" => 0xf5a3c0,
        "C#" => 0x5bb36b,
        "Go" => 0x4fc8e0,
        "Python" => 0x5a9fd4,
        "JavaScript" => 0xf1dc5a,
        "TypeScript" => 0x4f8fdc,
        "TSX" => 0x7fb0ec,
        "JSX" => 0xf5e78f,
        "Java" => 0xd9893b,
        "Kotlin" => 0xa97bff,
        "Swift" => 0xf5734a,
        "Objective-C" => 0x6f9be8,
        "Ruby" => 0xe0525c,
        "PHP" => 0x8892d6,
        "Perl" => 0x5f7fd0,
        "Shell" | "Bash" | "Zsh" => 0x8fd16a,
        "Fish" => 0x6cc59a,
        "PowerShell" => 0x4a90c8,
        "Lua" => 0x6d7fe0,
        "Tcl" => 0xe8c98e,
        "Haskell" => 0xa57fd8,
        "OCaml" => 0xef8a3c,
        "Elixir" => 0xa07ac4,
        "Erlang" => 0xc1555f,
        "Clojure" => 0x7bc46a,
        "Scala" => 0xdc4d4d,
        "Dart" => 0x3bc2b8,
        "Zig" => 0xf0a43c,
        "Nix" => 0x8aa4e8,
        "Julia" => 0xa77fd4,
        "R" => 0x4a8ad8,
        "Markdown" | "MDX" => 0x9fb8d0,
        "AsciiDoc" => 0xe6b450,
        "reStructuredText" => 0xb7a68a,
        "Plain Text" => 0xc49ac8,
        "HTML" => 0xf0764f,
        "CSS" => 0xa680e0,
        "Sass" | "LESS" => 0xd77fa8,
        "Vue" => 0x5ccf98,
        "Svelte" => 0xff6e40,
        "Astro" => 0xf27d5a,
        "TOML" => 0xc7834f,
        "YAML" => 0xd8c46a,
        "JSON" => 0xd6d6a0,
        "XML" => 0x7ec7b7,
        "SQL" => 0xe0a85c,
        "Makefile" => 0x7a9c4f,
        "CMake" => 0x5fa35f,
        "Dockerfile" => 0x5b9be0,
        "HCL" => 0x9a7cf0,
        "Vim Script" => 0x4fb06c,
        "Emacs Lisp" => 0xb48ae0,
        "Assembly" => 0x9c8d72,
        "Protocol Buffers" => 0x8ab4e8,
        "GraphQL" => 0xe25aa8,
        "TeX" => 0x5aa36a,
        "Solidity" => 0x9a9a9a,
        _ => return None,
    };
    Some(Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8))
}

fn sparkline(values: &[u64], times: &[i64], width: usize) -> String {
    let n = values.len();
    let (t0, t1) = (times[0], times[n - 1]);
    let samples: Vec<u64> = (0..width)
        .map(|c| {
            let i = if t1 > t0 {
                let t = t0 as f64 + (t1 - t0) as f64 * (c + 1) as f64 / width as f64;
                times
                    .partition_point(|&x| (x as f64) <= t)
                    .saturating_sub(1)
            } else {
                ((c + 1) * n / width).saturating_sub(1)
            };
            values[i.min(n - 1)]
        })
        .collect();
    let max = samples.iter().copied().max().unwrap_or(0).max(1);
    samples
        .iter()
        .map(|&v| {
            if v == 0 {
                ' '
            } else {
                LOWER[1 + ((v as f64 / max as f64) * 7.0).round() as usize].min('█')
            }
        })
        .collect()
}

/// Tick step (1/2/2.5/5 x 10^k, 3 to 6 ticks) and an axis top just above the
/// peak, so the area fills the chart.
fn y_scale(peak: f64) -> (f64, f64) {
    let top = (peak * 1.04).max(1.0);
    let mut step = 10f64.powf((top / 10.0).log10().floor()).max(1.0);
    'outer: loop {
        for m in [1.0, 2.0, 2.5, 5.0] {
            if (top / (m * step)).floor() <= 6.0 {
                step *= m;
                break 'outer;
            }
        }
        step *= 10.0;
    }
    (step, top)
}

/// 12500 -> "12.5K"
fn short(v: f64) -> String {
    let (d, suffix) = if v >= 1e9 {
        (1e9, "B")
    } else if v >= 1e6 {
        (1e6, "M")
    } else if v >= 1e3 {
        (1e3, "K")
    } else {
        (1.0, "")
    };
    let x = v / d;
    if (x - x.round()).abs() < 1e-9 {
        format!("{}{suffix}", x.round() as i64)
    } else {
        format!("{x:.1}{suffix}")
    }
}

/// Tick columns and labels for a time axis spanning `width` columns.
fn x_ticks(t0: i64, t1: i64, width: usize, n: usize) -> Vec<(usize, String)> {
    let col = |t: i64| -> usize {
        (((t - t0) as f64 / (t1 - t0) as f64) * width as f64)
            .floor()
            .clamp(0.0, (width - 1) as f64) as usize
    };
    if t1 <= t0 {
        // no time spread: label commit indices
        return vec![(0, "1".into()), (width - 1, n.to_string())];
    }
    let span_days = (t1 - t0) as f64 / 86_400.0;
    // (step in months, or 0 = use days), label kind
    let candidates: [(i64, i64); 14] = [
        (0, 1),
        (0, 2),
        (0, 7),
        (0, 14),
        (1, 0),
        (2, 0),
        (3, 0),
        (6, 0),
        (12, 0),
        (24, 0),
        (60, 0),
        (120, 0),
        (240, 0),
        (600, 0),
    ];
    let (d0, d1) = (t0.div_euclid(86_400), t1.div_euclid(86_400));
    for (months, days) in candidates {
        let label_w = if months >= 12 { 4 } else { 8 };
        let count = if months > 0 {
            span_days / (months as f64 * 30.44)
        } else {
            span_days / days as f64
        };
        if count * (label_w as f64 + 3.0) > width as f64 {
            continue;
        }
        let mut out = Vec::new();
        if months > 0 {
            let (y0, m0, _) = term::civil(d0);
            // first boundary at or after t0 aligned to the step
            let mut idx = y0 * 12 + (m0 as i64 - 1);
            idx = (idx + months - 1).div_euclid(months) * months;
            loop {
                let (y, m) = (idx.div_euclid(12), (idx.rem_euclid(12) + 1) as u32);
                let day = term::days_from_civil(y, m, 1);
                if day > d1 {
                    break;
                }
                if day >= d0 {
                    let text = if months >= 12 {
                        format!("{y}")
                    } else {
                        format!("{} {y}", term::MONTHS[m as usize - 1])
                    };
                    out.push((col(day * 86_400), text));
                }
                idx += months;
            }
        } else {
            let mut day = d0 + (days - d0.rem_euclid(days)) % days;
            while day <= d1 {
                let (_, m, d) = term::civil(day);
                out.push((
                    col(day * 86_400),
                    format!("{} {d}", term::MONTHS[m as usize - 1]),
                ));
                day += days;
            }
        }
        if out.len() >= 2 || months >= 600 {
            return out;
        }
    }
    vec![(0, term::date(t0)), (width - 1, term::date(t1))]
}

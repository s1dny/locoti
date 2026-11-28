//! Terminal size, colors and date formatting.

use std::fmt::Write as _;

#[cfg(unix)]
mod sys {
    #[repr(C)]
    #[derive(Default)]
    pub struct Winsize {
        pub rows: u16,
        pub cols: u16,
        pub xpixel: u16,
        pub ypixel: u16,
    }
    unsafe extern "C" {
        pub fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    pub const TIOCGWINSZ: std::ffi::c_ulong = 0x4008_7468;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    pub const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;
}

/// (columns, rows) of the controlling terminal.
pub fn size() -> (usize, usize) {
    let env = |k: &str| {
        std::env::var(k)
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v > 0)
    };
    #[cfg(unix)]
    for fd in [1, 2, 0] {
        let mut ws = sys::Winsize::default();
        // SAFETY: TIOCGWINSZ writes a winsize struct.
        if unsafe { sys::ioctl(fd, sys::TIOCGWINSZ, &mut ws as *mut sys::Winsize) } == 0
            && ws.cols > 0
        {
            return (ws.cols as usize, ws.rows.max(1) as usize);
        }
    }
    (env("COLUMNS").unwrap_or(100), env("LINES").unwrap_or(32))
}

pub fn truecolor() -> bool {
    std::env::var("COLORTERM").is_ok_and(|v| v.contains("truecolor") || v.contains("24bit"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

pub struct Paint {
    pub on: bool,
    pub truecolor: bool,
}

impl Paint {
    pub fn fg(&self, s: &mut String, c: Rgb) {
        if self.on {
            self.code(s, 38, c);
        }
    }
    pub fn bg(&self, s: &mut String, c: Rgb) {
        if self.on {
            self.code(s, 48, c);
        }
    }
    fn code(&self, s: &mut String, layer: u8, c: Rgb) {
        if self.truecolor {
            let _ = write!(s, "\x1b[{layer};2;{};{};{}m", c.0, c.1, c.2);
        } else {
            let _ = write!(s, "\x1b[{layer};5;{}m", xterm256(c));
        }
    }
    pub fn raw(&self, s: &mut String, code: &str) {
        if self.on {
            s.push_str("\x1b[");
            s.push_str(code);
            s.push('m');
        }
    }
    pub fn reset(&self, s: &mut String) {
        if self.on {
            s.push_str("\x1b[0m");
        }
    }
}

/// Nearest xterm-256 color (6x6x6 cube or grey ramp).
fn xterm256(Rgb(r, g, b): Rgb) -> u8 {
    let level = |v: u8| -> (u8, i32) {
        const STEPS: [i32; 6] = [0, 95, 135, 175, 215, 255];
        let (i, s) = STEPS
            .iter()
            .enumerate()
            .min_by_key(|(_, s)| (**s - v as i32).abs())
            .unwrap();
        (i as u8, *s)
    };
    let (ri, rv) = level(r);
    let (gi, gv) = level(g);
    let (bi, bv) = level(b);
    let cube_err = (rv - r as i32).pow(2) + (gv - g as i32).pow(2) + (bv - b as i32).pow(2);
    let avg = (r as i32 + g as i32 + b as i32) / 3;
    let gi_idx = ((avg - 8).max(0) / 10).min(23);
    let gv2 = 8 + gi_idx * 10;
    let grey_err = 3 * (gv2 - avg).pow(2);
    if grey_err < cube_err {
        232 + gi_idx as u8
    } else {
        16 + 36 * ri + 6 * gi + bi
    }
}

/// Days since 1970-01-01 -> (year, month, day), proleptic Gregorian.
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

/// (year, month, day) -> days since 1970-01-01.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn rfc3339(ts: i64) -> String {
    let (y, m, d) = civil(ts.div_euclid(86_400));
    let s = ts.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

pub fn date(ts: i64) -> String {
    let (y, m, d) = civil(ts.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

pub const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Terminal display width, counting every char as one cell (all text we
/// print is narrow).
pub fn width(s: &str) -> usize {
    s.chars().count()
}

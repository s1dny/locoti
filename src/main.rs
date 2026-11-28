mod git;
mod graph;
mod hash;
mod ignore;
mod inflate;
mod lang;
mod scan;
mod term;

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Errors

pub struct Error(String);

impl Error {
    pub fn msg(s: String) -> Error {
        Error(s)
    }
    pub fn io(path: &Path, e: io::Error) -> Error {
        Error(format!("{}: {e}", path.display()))
    }
}

impl std::fmt::Debug for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[macro_export]
macro_rules! bail {
    ($($t:tt)*) => { return Err($crate::Error::msg(format!($($t)*))) };
}

// ---------------------------------------------------------------------------
// Command line

const HELP: &str = "\
Count lines of code over a git repository's history.

Usage: locoti [OPTIONS] [PATH]

Arguments:
  [PATH]  Path inside the repository to analyze [default: .]

Options:
  -r, --rev <REV>                 Commit to analyze up to [default: HEAD]
  -a, --all-commits               Every commit reachable from REV, ordered by time,
                                  instead of the first-parent history
  -f, --format <FORMAT>           graph or csv [default: graph on a terminal, else csv]
      --exclude-language <LANG>   Leave a language out; repeat or comma-separate
      --include-language <LANG>   Count a language excluded by default (SQL, JSON)
      --hidden                    Count hidden files and directories
      --top <N>                   Languages drawn in the graph [default: 6]
      --color <WHEN>              auto, always or never [default: auto]
  -j, --threads <N>               Worker threads [default: all cores]
      --list-languages            Print the languages locoti recognizes
  -h, --help                      Print help
  -V, --version                   Print version
";

#[derive(PartialEq)]
enum Format {
    Auto,
    Csv,
    Graph,
}

struct Args {
    path: PathBuf,
    rev: String,
    all: bool,
    format: Format,
    exclude: Vec<String>,
    include: Vec<String>,
    hidden: bool,
    top: usize,
    color: Option<bool>,
    threads: usize,
}

fn parse_args() -> Result<Option<Args>> {
    let mut a = Args {
        path: PathBuf::from("."),
        rev: "HEAD".into(),
        all: false,
        format: Format::Auto,
        exclude: Vec::new(),
        include: Vec::new(),
        hidden: false,
        top: 6,
        color: None,
        threads: std::thread::available_parallelism().map_or(4, |n| n.get()),
    };
    let mut path_set = false;
    let mut it = std::env::args_os().skip(1);
    while let Some(raw) = it.next() {
        let arg = raw.to_string_lossy().into_owned();
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            // short option with its value attached: -j4, -rmain, -fcsv
            _ if arg.len() > 2
                && arg.starts_with('-')
                && !arg.starts_with("--")
                && "rfj".contains(&arg[1..2]) =>
            {
                (arg[..2].to_string(), Some(arg[2..].to_string()))
            }
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String> {
            if let Some(v) = inline.clone() {
                return Ok(v);
            }
            it.next()
                .map(|v| v.to_string_lossy().into_owned())
                .ok_or_else(|| Error(format!("{name} needs a value")))
        };
        match flag.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("locoti {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--list-languages" => {
                let mut out = io::stdout().lock();
                for l in lang::LANGUAGES {
                    let _ = writeln!(out, "{}", l.name);
                }
                return Ok(None);
            }
            "-r" | "--rev" => a.rev = value(&flag)?,
            "-a" | "--all-commits" => a.all = true,
            "-f" | "--format" => {
                a.format = match value(&flag)?.as_str() {
                    "csv" => Format::Csv,
                    "graph" => Format::Graph,
                    other => bail!("unknown format '{other}' (expected graph or csv)"),
                }
            }
            "--exclude-language" => a
                .exclude
                .extend(value(&flag)?.split(',').map(|s| s.trim().to_string())),
            "--include-language" => a
                .include
                .extend(value(&flag)?.split(',').map(|s| s.trim().to_string())),
            "--hidden" => a.hidden = true,
            "--top" => {
                a.top = value(&flag)?
                    .parse()
                    .map_err(|_| Error("--top expects a number".into()))?
            }
            "-j" | "--threads" => {
                a.threads = value(&flag)?
                    .parse()
                    .map_err(|_| Error("--threads expects a number".into()))?;
                a.threads = a.threads.max(1);
            }
            "--color" | "--colour" => {
                a.color = match value(&flag)?.as_str() {
                    "auto" => None,
                    "always" => Some(true),
                    "never" => Some(false),
                    other => bail!("unknown --color value '{other}'"),
                }
            }
            s if s.starts_with('-') && s.len() > 1 => bail!("unknown option '{s}' (see --help)"),
            _ => {
                if path_set {
                    bail!("unexpected argument '{arg}'");
                }
                a.path = PathBuf::from(raw);
                path_set = true;
            }
        }
    }
    Ok(Some(a))
}

fn excluded_languages(a: &Args) -> Result<Vec<bool>> {
    let mut ex = vec![false; lang::count()];
    let lookup = |name: &str| {
        lang::find(name)
            .ok_or_else(|| Error(format!("unknown language '{name}' (see --list-languages)")))
    };
    for n in lang::DEFAULT_EXCLUDED {
        ex[lookup(n)? as usize] = true;
    }
    for n in a.exclude.iter().filter(|s| !s.is_empty()) {
        ex[lookup(n)? as usize] = true;
    }
    for n in a.include.iter().filter(|s| !s.is_empty()) {
        ex[lookup(n)? as usize] = false;
    }
    Ok(ex)
}

fn main() {
    match run() {
        Ok(()) => {}
        Err(e) => {
            eprintln!("locoti: {}", e.0);
            std::process::exit(1);
        }
    }
}

fn run() -> Result<()> {
    let Some(args) = parse_args()? else {
        return Ok(());
    };
    let excluded = excluded_languages(&args)?;
    let stdout_tty = io::stdout().is_terminal();
    let graph = match args.format {
        Format::Graph => true,
        Format::Csv => false,
        Format::Auto => stdout_tty,
    };

    let repo = git::Repo::discover(&args.path)?;
    let mut reader = git::Reader::new(&repo.odb, 1 << 20);
    let tip = repo.resolve(&args.rev, &mut reader)?;
    drop(reader);

    let progress = scan::Progress {
        commits_done: AtomicUsize::new(0),
        commits_total: AtomicUsize::new(0),
        listing: AtomicBool::new(true),
    };
    let opts = scan::Options {
        excluded,
        hidden: args.hidden,
        threads: args.threads,
    };
    let done = AtomicBool::new(false);
    let history = std::thread::scope(|s| {
        let reporter = io::stderr()
            .is_terminal()
            .then(|| s.spawn(|| report_progress(&progress, &done)));
        let result = scan::list_commits(&repo, tip, args.all, &progress)
            .and_then(|commits| scan::scan(&repo, commits, &opts, &progress));
        done.store(true, Ordering::Relaxed);
        if let Some(r) = reporter {
            let _ = r.join();
        }
        result
    })?;

    let series = Series::build(history);
    let out = io::stdout().lock();
    let res = if graph {
        let color = args
            .color
            .unwrap_or(stdout_tty && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()));
        let name = repo
            .work_dir
            .as_deref()
            .unwrap_or(&repo.git_dir)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let rev = if args.rev == "HEAD" {
            repo.head_branch().unwrap_or_else(|| "HEAD".into())
        } else {
            args.rev.clone()
        };
        graph::render(
            out,
            &series,
            &graph::Labels { repo: name, rev },
            args.top,
            color,
        )
    } else {
        write_csv(out, &series)
    };
    match res {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        r => r.map_err(|e| Error(format!("failed to write output: {e}"))),
    }
}

fn report_progress(p: &scan::Progress, done: &AtomicBool) {
    let start = Instant::now();
    let mut shown = false;
    let mut err = io::stderr();
    while !done.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(80));
        if start.elapsed() < Duration::from_millis(400) {
            continue;
        }
        let total = p.commits_total.load(Ordering::Relaxed);
        let line = if p.listing.load(Ordering::Relaxed) {
            format!("reading history… {} commits", fmt_int(total as i64))
        } else {
            let d = p.commits_done.load(Ordering::Relaxed);
            let pct = if total == 0 { 0 } else { d * 100 / total };
            format!(
                "counting lines… {}/{} commits ({pct}%)",
                fmt_int(d as i64),
                fmt_int(total as i64)
            )
        };
        let _ = write!(err, "\r\x1b[2K{line}");
        let _ = err.flush();
        shown = true;
    }
    if shown {
        let _ = write!(err, "\r\x1b[2K");
        let _ = err.flush();
    }
}

// ---------------------------------------------------------------------------
// Per-commit totals

pub struct Series {
    pub commits: Vec<scan::CommitInfo>,
    /// languages with lines at some point, sorted by name
    pub langs: Vec<lang::LangId>,
    /// totals[i * langs.len() + j]: lines of `langs[j]` at commit `i`
    pub totals: Vec<u64>,
}

impl Series {
    fn build(h: scan::History) -> Series {
        let n = h.commits.len();
        let mut seen = vec![false; lang::count()];
        for &(l, _) in &h.changes {
            seen[l as usize] = true;
        }
        let mut langs: Vec<lang::LangId> = (0..lang::count() as u16)
            .filter(|&l| seen[l as usize])
            .collect();
        langs.sort_by_key(|&l| lang::name(l).to_ascii_lowercase());
        let mut col = vec![usize::MAX; lang::count()];
        for (j, &l) in langs.iter().enumerate() {
            col[l as usize] = j;
        }
        let w = langs.len();
        // each commit's totals are its base's totals plus its own changes;
        // bases are resolved first even if clock skew puts them later
        let mut totals = vec![0u64; n * w];
        let mut done = vec![false; n];
        let mut cur = vec![0i64; w];
        let mut stack = Vec::new();
        for start in 0..n {
            let mut i = start;
            while !done[i] {
                stack.push(i);
                match h.commits[i].base {
                    scan::NO_BASE => break,
                    b => i = b as usize,
                }
            }
            while let Some(i) = stack.pop() {
                match h.commits[i].base {
                    scan::NO_BASE => cur.fill(0),
                    b => {
                        for j in 0..w {
                            cur[j] = totals[b as usize * w + j] as i64;
                        }
                    }
                }
                for &(l, d) in &h.changes[h.bounds[i]..h.bounds[i + 1]] {
                    cur[col[l as usize]] += d;
                }
                for j in 0..w {
                    totals[i * w + j] = cur[j].max(0) as u64;
                }
                done[i] = true;
            }
        }
        Series {
            commits: h.commits,
            langs,
            totals,
        }
    }

    pub fn row(&self, i: usize) -> &[u64] {
        let w = self.langs.len();
        &self.totals[i * w..(i + 1) * w]
    }

    pub fn total(&self, i: usize) -> u64 {
        self.row(i).iter().sum()
    }
}

fn write_csv(out: impl Write, s: &Series) -> io::Result<()> {
    let mut w = io::BufWriter::with_capacity(1 << 16, out);
    w.write_all(b"Commit,Time,Total")?;
    for &l in &s.langs {
        w.write_all(b",")?;
        let name = lang::name(l);
        if name.contains([',', '"']) {
            write!(w, "\"{}\"", name.replace('"', "\"\""))?;
        } else {
            w.write_all(name.as_bytes())?;
        }
    }
    w.write_all(b"\n")?;
    let mut num = itoa::Buf::default();
    for (i, c) in s.commits.iter().enumerate() {
        w.write_all(c.oid.hex().as_bytes())?;
        w.write_all(b",")?;
        w.write_all(term::rfc3339(c.time).as_bytes())?;
        w.write_all(b",")?;
        w.write_all(num.format(s.total(i)))?;
        for &v in s.row(i) {
            w.write_all(b",")?;
            w.write_all(num.format(v))?;
        }
        w.write_all(b"\n")?;
    }
    w.flush()
}

mod itoa {
    #[derive(Default)]
    pub struct Buf([u8; 20]);
    impl Buf {
        pub fn format(&mut self, mut v: u64) -> &[u8] {
            let mut i = 20;
            loop {
                i -= 1;
                self.0[i] = b'0' + (v % 10) as u8;
                v /= 10;
                if v == 0 {
                    break;
                }
            }
            &self.0[i..]
        }
    }
}

/// 1234567 -> "1,234,567"
pub fn fmt_int(v: i64) -> String {
    let digits = v.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if v < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

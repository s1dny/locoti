# Locoti

Locoti is inspired by [Locot](https://github.com/vacekj/locot). A simple utility for tracking lines of code over time in a Git repository. Draws a graph in the terminal and outputs CSV for visualization and analysis.

## Improvements over Locot

- Reads Git's object database directly (pack files, deltas and loose objects) with its own zlib decoder, instead of cloning and checking out every revision
- Diffs each commit against its first parent, so unchanged subtrees are skipped and each file version is read once
- Scans history in parallel across all cores
- Respects `.gitignore` and `.ignore` rules as they were at each commit, and skips hidden files, `target/` and binary files
- Detects languages for extensionless files via shebangs
- Draws a stacked graph of lines per language over time when run in a terminal
- No dependencies

## Install

From crates.io:

```bash
cargo install locoti
```

From this repository:

```bash
cargo install --path .
```

## Usage

Run interactively in a terminal to see a graph:

```bash
locoti
```

Analyze the current repository and save the results as CSV:

```bash
locoti > results.csv
```

Analyze a specific repository path:

```bash
locoti /path/to/repo > results.csv
```

### CLI options

| Option | Description |
| --- | --- |
| `<PATH>` | Path inside the repository to analyze (default: `.`) |
| `-r`, `--rev <REV>` | Commit to analyze up to (default: `HEAD`) |
| `-a`, `--all-commits` | Include every commit reachable from `REV`, ordered by time, instead of the first-parent history |
| `-f`, `--format <FORMAT>` | `graph` or `csv` (interactive terminals show a graph, redirected stdout is CSV) |
| `--exclude-language <LANGUAGE>` | Exclude a language from totals and CSV columns; repeat or comma-separate values |
| `--include-language <LANGUAGE>` | Include a language that is excluded by default (SQL, JSON); repeat or comma-separate values |
| `--hidden` | Count hidden files and directories |
| `--top <N>` | Languages drawn in the graph before the rest are grouped as "Other" (default: 6) |
| `--color <WHEN>` | `auto`, `always` or `never` |
| `-j`, `--threads <N>` | Worker threads (default: all cores) |
| `--list-languages` | Print the languages locoti recognizes |
| `-h`, `--help` | Print help |
| `-V`, `--version` | Print version |

## Output format

When stdout is attached to a terminal, `locoti` renders a stacked graph of lines per language over the commit history, with each language in its own color. The header shows the branch, commit count, current total lines and date range, and the legend lists each language's lines, share and trend. Redirect stdout to a file to get CSV.

The CSV contains:

- `Commit`: commit hash
- `Time`: commit timestamp (UTC, RFC 3339 format)
- `Total`: total lines counted at that commit, after language exclusions
- Language columns: one column per language with non-zero lines in at least one commit

### Example output

| Commit                                   | Time                 | Total | Markdown | Rust | TOML |
|------------------------------------------|----------------------|-------|----------|------|------|
| 12dc64b1fc45f7369022a980da9077e22be48f7c | 2026-03-04T06:20:37Z | 264   | 63       | 180  | 21   |
| 30ca29a1bf29bb100c28aeef3f589707caa5e70c | 2026-03-04T06:53:29Z | 357   | 70       | 266  | 21   |
| 96850509af5f55aa8b88f3f8aeb6cb94d05e7490 | 2026-03-04T22:14:53Z | 355   | 70       | 264  | 21   |

## License

GNU GPL v3

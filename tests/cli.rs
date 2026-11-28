//! End-to-end tests: build real repositories with the git CLI and check what
//! the locoti binary reports for them.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Repo {
    dir: PathBuf,
    clock: u64,
}

impl Repo {
    fn new(name: &str) -> Repo {
        let dir = std::env::temp_dir().join(format!("locoti-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let r = Repo {
            dir,
            clock: 1_700_000_000,
        };
        r.git(&["init", "-q", "-b", "main"]);
        r
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
            ])
            .args(args)
            .current_dir(&self.dir)
            .env("GIT_AUTHOR_DATE", format!("{} +0000", self.clock))
            .env("GIT_COMMITTER_DATE", format!("{} +0000", self.clock))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn write(&self, path: &str, content: &str) {
        let p = self.dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    fn rm(&self, path: &str) {
        std::fs::remove_file(self.dir.join(path)).unwrap();
    }

    fn commit(&mut self, msg: &str) -> String {
        self.clock += 86_400;
        self.git(&["add", "-A", "-f"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"]).trim().to_string()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn locoti(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_locoti"))
        .args(args)
        .arg(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "locoti {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Parses CSV output into (header, rows).
fn csv(text: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let mut lines = text
        .lines()
        .map(|l| l.split(',').map(str::to_string).collect::<Vec<_>>());
    let header = lines.next().unwrap();
    (header, lines.collect())
}

/// Value of `column` in `row`, or 0 when the column is absent.
fn get(header: &[String], row: &[String], column: &str) -> u64 {
    header
        .iter()
        .position(|h| h == column)
        .map_or(0, |i| row[i].parse().unwrap())
}

fn lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i}\n")).collect()
}

#[test]
fn counts_lines_per_language_over_history() {
    let mut r = Repo::new("basic");
    r.write("src/main.rs", &lines(10));
    r.write("README.md", "# hi\nthere"); // no trailing newline: still 2 lines
    let c1 = r.commit("one");
    r.write("src/lib.rs", &lines(5));
    r.write("src/main.rs", &lines(7));
    let c2 = r.commit("two");
    r.rm("README.md");
    let c3 = r.commit("three");

    let (h, rows) = csv(&locoti(&r.dir, &["-f", "csv"]));
    assert_eq!(&h[..3], ["Commit", "Time", "Total"]);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][0], c1);
    assert_eq!(rows[1][0], c2);
    assert_eq!(rows[2][0], c3);
    assert_eq!(rows[0][1], "2023-11-15T22:13:20Z");
    assert_eq!(
        (
            get(&h, &rows[0], "Rust"),
            get(&h, &rows[0], "Markdown"),
            get(&h, &rows[0], "Total")
        ),
        (10, 2, 12)
    );
    assert_eq!(
        (get(&h, &rows[1], "Rust"), get(&h, &rows[1], "Total")),
        (12, 14)
    );
    assert_eq!(
        (get(&h, &rows[2], "Markdown"), get(&h, &rows[2], "Total")),
        (0, 12)
    );
}

#[test]
fn honours_ignore_rules_hidden_files_and_exclusions() {
    let mut r = Repo::new("ignore");
    r.write(
        ".gitignore",
        "/build\nlogs/\n*.gen.rs\n!keep.gen.rs\ndocs/**/draft.md\n",
    );
    r.write("build/out.rs", &lines(100)); // anchored dir
    r.write("sub/build/ok.rs", &lines(3)); // anchored rule does not reach here
    r.write("sub/logs/x.rs", &lines(100)); // dir-only rule at any depth
    r.write("a.gen.rs", &lines(100));
    r.write("keep.gen.rs", &lines(4)); // re-included by negation
    r.write("docs/x/y/draft.md", &lines(100));
    r.write("docs/notes.md", &lines(2));
    r.write("sub/.ignore", "*.py\n");
    r.write("sub/tool.py", &lines(100));
    r.write("top.py", &lines(6)); // .ignore in sub/ does not apply here
    r.write(".github/ci.yml", &lines(100)); // hidden
    r.write("target/debug/x.rs", &lines(100)); // target/
    r.write("data.json", &lines(100)); // JSON is excluded by default
    r.write("query.sql", &lines(100)); // so is SQL
    r.write("run", "#!/usr/bin/env -S python3 -u\nprint(1)\n"); // shebang
    r.write("notes", "plain words\n"); // no extension, no shebang
    r.write("logo.rs", "\0\0binary\n"); // NUL byte: binary, not counted
    r.commit("all");

    let (h, rows) = csv(&locoti(&r.dir, &["-f", "csv"]));
    let row = &rows[0];
    assert_eq!(get(&h, row, "Rust"), 3 + 4);
    assert_eq!(get(&h, row, "Markdown"), 2);
    assert_eq!(get(&h, row, "Python"), 6 + 2);
    assert_eq!(get(&h, row, "Total"), 7 + 2 + 8);
    assert!(!h.iter().any(|c| c == "JSON" || c == "SQL" || c == "YAML"));

    let (h, rows) = csv(&locoti(
        &r.dir,
        &[
            "-f",
            "csv",
            "--include-language",
            "json",
            "--exclude-language=python,markdown",
            "--hidden",
        ],
    ));
    let row = &rows[0];
    assert_eq!(get(&h, row, "JSON"), 100);
    assert_eq!(get(&h, row, "YAML"), 100);
    assert_eq!(get(&h, row, "Python"), 0);
    assert_eq!(get(&h, row, "Total"), 100 + 100 + 7);
}

#[test]
fn ignore_file_changes_recount_affected_files() {
    let mut r = Repo::new("ignore-change");
    r.write("gen/a.rs", &lines(50));
    r.write("src/b.rs", &lines(5));
    r.commit("one");
    r.write(".gitignore", "gen/\n");
    r.commit("ignore gen");
    r.write(".gitignore", "gen/\n/other\n");
    r.commit("unrelated rule");
    r.write(".gitignore", "");
    r.commit("unignore");

    let (h, rows) = csv(&locoti(&r.dir, &["-f", "csv"]));
    let totals: Vec<u64> = rows.iter().map(|row| get(&h, row, "Total")).collect();
    assert_eq!(totals, [55, 5, 5, 55]);
}

#[test]
fn anchored_and_unanchored_rules_with_the_same_name_stay_distinct() {
    let mut r = Repo::new("anchoring");
    // "lib" unanchored in one file, "/lib" anchored in another
    r.write("a/.gitignore", "lib\n");
    r.write("a/lib/x.rs", &lines(100));
    r.commit("one");
    r.write(".gitignore", "/lib\n");
    r.write("b/lib/y.rs", &lines(7)); // only the root lib/ is ignored
    r.write("lib/z.rs", &lines(100));
    r.commit("two");

    let (h, rows) = csv(&locoti(&r.dir, &["-f", "csv"]));
    assert_eq!(
        rows.iter()
            .map(|row| get(&h, row, "Total"))
            .collect::<Vec<_>>(),
        [0, 7]
    );
}

#[test]
fn packed_repository_matches_loose_objects() {
    let mut r = Repo::new("packed");
    for i in 0..30 {
        // growing files make git store deltas against each other
        r.write("src/lib.rs", &lines(200 + i * 13));
        r.write(&format!("src/m{}.rs", i % 7), &lines(i * 3 + 1));
        r.write(
            "docs/guide.md",
            &format!("{}{}", lines(80), "x\n".repeat(i)),
        );
        r.commit(&format!("c{i}"));
    }
    let loose = locoti(&r.dir, &["-f", "csv"]);
    r.git(&["gc", "-q", "--aggressive", "--prune=now"]);
    assert!(
        std::fs::read_dir(r.dir.join(".git/objects/pack"))
            .unwrap()
            .count()
            >= 2
    );
    let packed = locoti(&r.dir, &["-f", "csv"]);
    assert_eq!(loose, packed);
    let single_thread = locoti(&r.dir, &["-f", "csv", "-j", "1"]);
    assert_eq!(packed, single_thread);
    let (h, rows) = csv(&packed);
    assert_eq!(rows.len(), 30);
    let last = rows.last().unwrap();
    let expected_rust = (200 + 29 * 13)
        + (0..7)
            .map(|k| (22..30).rev().find(|i| i % 7 == k).unwrap() * 3 + 1)
            .sum::<usize>();
    assert_eq!(get(&h, last, "Rust") as usize, expected_rust);
    assert_eq!(get(&h, last, "Markdown"), 80 + 29);
}

#[test]
fn first_parent_by_default_all_commits_on_request() {
    let mut r = Repo::new("merge");
    r.write("a.rs", &lines(10));
    r.commit("base");
    r.git(&["checkout", "-q", "-b", "side"]);
    r.write("b.rs", &lines(20));
    r.commit("side work");
    r.git(&["checkout", "-q", "main"]);
    r.write("a.rs", &lines(12));
    r.commit("main work");
    r.clock += 86_400;
    r.git(&["merge", "-q", "--no-ff", "side", "-m", "merge"]);

    let (h, rows) = csv(&locoti(&r.dir, &["-f", "csv"]));
    assert_eq!(
        rows.iter()
            .map(|row| get(&h, row, "Total"))
            .collect::<Vec<_>>(),
        [10, 12, 32]
    );

    let (h, rows) = csv(&locoti(&r.dir, &["-f", "csv", "--all-commits"]));
    // time order: base, side work, main work, merge
    assert_eq!(
        rows.iter()
            .map(|row| get(&h, row, "Total"))
            .collect::<Vec<_>>(),
        [10, 30, 12, 32]
    );
}

#[test]
fn resolves_revisions_and_discovers_the_repository() {
    let mut r = Repo::new("revs");
    r.write("x/y/z.go", &lines(3));
    let first = r.commit("one");
    r.git(&["tag", "-a", "v1", "-m", "release"]);
    r.write("x/y/z.go", &lines(9));
    r.commit("two");

    let at_tag = locoti(&r.dir, &["-f", "csv", "-r", "v1"]);
    assert_eq!(csv(&at_tag).1.len(), 1);
    assert_eq!(locoti(&r.dir, &["-f", "csv", "--rev", &first[..8]]), at_tag);
    assert_eq!(locoti(&r.dir, &["-f", "csv", "-r", "HEAD~1"]), at_tag);
    // started from a subdirectory, still the whole repository
    let (h, rows) = csv(&locoti(&r.dir.join("x/y"), &["-f", "csv"]));
    assert_eq!(get(&h, rows.last().unwrap(), "Go"), 9);
}

#[test]
fn draws_a_graph() {
    let mut r = Repo::new("graph");
    for i in 1..=12 {
        r.clock += 20 * 86_400;
        r.write("main.rs", &lines(i * 100));
        r.write("README.md", &lines(i * 10));
        r.commit("c");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_locoti"))
        .args(["-f", "graph", "--color", "never"])
        .arg(&r.dir)
        .env("COLUMNS", "80")
        .env("LINES", "30")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("12 commits"), "{text}");
    assert!(
        text.contains("Rust") && text.contains("1,200") && text.contains("90.9%"),
        "{text}"
    );
    assert!(text.contains("1,320 lines"), "{text}");
    assert!(text.contains('█'));
    assert!(!text.contains('\x1b'), "no escape codes with --color never");
}

#[test]
fn reports_errors_plainly() {
    let r = Repo::new("empty");
    let out = Command::new(env!("CARGO_BIN_EXE_locoti"))
        .arg(&r.dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "locoti: the repository has no commits yet"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_locoti"))
        .args(["--exclude-language", "klingon", "."])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown language 'klingon'"));
}

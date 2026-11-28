//! Walks history and counts lines per language at every commit.
//!
//! Each commit is diffed against its first parent, so only changed subtrees
//! are visited and only new blob versions are read. Those diffs are
//! independent, so worker threads take chunks of history and blob line counts
//! are shared between them through a sharded cache.

use crate::git::{self, Kind, Obj, Oid, Reader, Repo, TreeIter};
use crate::hash::FastMap;
use crate::ignore::{self, CtxId, Ignores};
use crate::lang::{self, ByName, LangId};
use crate::{Error, Result};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub struct Options {
    pub excluded: Vec<bool>,
    pub hidden: bool,
    pub threads: usize,
}

pub struct CommitInfo {
    pub oid: Oid,
    pub tree: Oid,
    pub time: i64,
    /// index of the first parent in the commit list, or `NO_BASE`
    pub base: u32,
}

pub const NO_BASE: u32 = u32::MAX;

/// Line-count changes of each commit relative to its base, stored flat:
/// commit `i` owns `changes[bounds[i]..bounds[i + 1]]`.
pub struct History {
    pub commits: Vec<CommitInfo>,
    pub changes: Vec<(LangId, i64)>,
    pub bounds: Vec<usize>,
}

pub struct Progress {
    pub commits_done: AtomicUsize,
    pub commits_total: AtomicUsize,
    pub listing: AtomicBool,
}

/// Lists commits oldest first: the first-parent chain, or every reachable
/// commit ordered by committer time. Each commit records the index of its
/// first parent, which is what its line counts are diffed against.
pub fn list_commits(
    repo: &Repo,
    tip: Oid,
    all: bool,
    progress: &Progress,
) -> Result<Vec<CommitInfo>> {
    let mut reader = Reader::new(&repo.odb, 16 << 20);
    let mut out = Vec::new();
    if !all {
        let mut cur = Some(tip);
        while let Some(oid) = cur {
            let mut c = git::parse_commit(&reader.read_kind(&oid, Kind::Commit)?.data)?;
            if repo.shallow.contains(&oid) {
                c.parents.clear();
            }
            out.push(CommitInfo {
                oid,
                tree: c.tree,
                time: c.time,
                base: NO_BASE,
            });
            cur = c.parents.first().copied();
            progress.commits_total.store(out.len(), Ordering::Relaxed);
        }
        out.reverse();
        for (i, c) in out.iter_mut().enumerate().skip(1) {
            c.base = i as u32 - 1;
        }
    } else {
        let mut seen = crate::hash::FastSet::default();
        let mut stack = vec![tip];
        seen.insert(tip);
        let mut parents = Vec::new();
        while let Some(oid) = stack.pop() {
            let mut c = git::parse_commit(&reader.read_kind(&oid, Kind::Commit)?.data)?;
            if repo.shallow.contains(&oid) {
                c.parents.clear();
            }
            for p in &c.parents {
                if seen.insert(*p) {
                    stack.push(*p);
                }
            }
            parents.push(c.parents.first().copied());
            out.push(CommitInfo {
                oid,
                tree: c.tree,
                time: c.time,
                base: NO_BASE,
            });
            progress.commits_total.store(out.len(), Ordering::Relaxed);
        }
        let mut order: Vec<u32> = (0..out.len() as u32).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&out[a as usize], &out[b as usize]);
            a.time.cmp(&b.time).then(a.oid.cmp(&b.oid))
        });
        let mut pos = vec![0u32; out.len()];
        for (new, &old) in order.iter().enumerate() {
            pos[old as usize] = new as u32;
        }
        let index: FastMap<Oid, u32> = out
            .iter()
            .enumerate()
            .map(|(i, c)| (c.oid, pos[i]))
            .collect();
        let mut sorted: Vec<CommitInfo> = order
            .iter()
            .map(|&i| {
                let c = &out[i as usize];
                CommitInfo {
                    oid: c.oid,
                    tree: c.tree,
                    time: c.time,
                    base: NO_BASE,
                }
            })
            .collect();
        for (old, p) in parents.iter().enumerate() {
            if let Some(p) = p {
                sorted[pos[old] as usize].base = index[p];
            }
        }
        out = sorted;
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct BlobInfo {
    lines: u32,
    shebang: LangId,
}

const NO_LANG: LangId = LangId::MAX;

struct BlobCache {
    shards: Vec<Mutex<FastMap<Oid, BlobInfo>>>,
}

impl BlobCache {
    fn shard(&self, oid: &Oid) -> &Mutex<FastMap<Oid, BlobInfo>> {
        &self.shards[(oid.0[1] as usize) & (self.shards.len() - 1)]
    }
}

pub fn scan(
    repo: &Repo,
    commits: Vec<CommitInfo>,
    opts: &Options,
    progress: &Progress,
) -> Result<History> {
    let n = commits.len();
    progress.commits_total.store(n, Ordering::Relaxed);
    progress.listing.store(false, Ordering::Relaxed);
    let threads = opts.threads.clamp(1, 256).min(n.div_ceil(16).max(1));
    // More chunks than threads balances uneven history; each extra chunk
    // costs one ordinary diff, so this is cheap.
    let nchunks = if threads == 1 {
        1
    } else {
        (threads * 4).min(n)
    };
    let chunk_len = n.div_ceil(nchunks.max(1)).max(1);
    let nchunks = n.div_ceil(chunk_len);

    let blobs = BlobCache {
        shards: (0..64).map(|_| Mutex::new(FastMap::default())).collect(),
    };
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let results: Mutex<Vec<Option<(Vec<(LangId, i64)>, Vec<usize>)>>> =
        Mutex::new((0..nchunks).map(|_| None).collect());
    let first_error: Mutex<Option<Error>> = Mutex::new(None);
    // delta-base cache: about twice the packed size, shared out across threads
    let cache_bytes = ((repo.odb.packed_bytes() * 2).clamp(32 << 20, 256 << 20) / threads)
        .clamp(4 << 20, 64 << 20);

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut w = Walker {
                    reader: Reader::new(&repo.odb, cache_bytes),
                    ign: Ignores::new(opts.hidden),
                    ign_files: FastMap::default(),
                    trees: [FastMap::default(), FastMap::default()],
                    tree_bytes: 0,
                    blobs: &blobs,
                    excluded: &opts.excluded,
                    acc: vec![0; lang::count()],
                    touched: Vec::new(),
                };
                loop {
                    let c = next.fetch_add(1, Ordering::Relaxed);
                    if c >= nchunks || failed.load(Ordering::Relaxed) {
                        break;
                    }
                    let start = c * chunk_len;
                    let end = (start + chunk_len).min(n);
                    let mut changes = Vec::new();
                    let mut bounds = Vec::with_capacity(end - start);
                    for commit in &commits[start..end] {
                        bounds.push(changes.len());
                        let prev =
                            (commit.base != NO_BASE).then(|| commits[commit.base as usize].tree);
                        if prev != Some(commit.tree) {
                            let r = w.diff_dir(
                                prev.map(|t| (t, ignore::EMPTY)),
                                Some((commit.tree, ignore::EMPTY)),
                            );
                            if let Err(e) = r {
                                failed.store(true, Ordering::Relaxed);
                                first_error.lock().unwrap().get_or_insert(e);
                                return;
                            }
                            w.flush(&mut changes);
                        }
                        progress.commits_done.fetch_add(1, Ordering::Relaxed);
                    }
                    results.lock().unwrap()[c] = Some((changes, bounds));
                }
            });
        }
    });

    if let Some(e) = first_error.into_inner().unwrap() {
        return Err(e);
    }
    let mut changes = Vec::new();
    let mut bounds = Vec::with_capacity(n + 1);
    for r in results.into_inner().unwrap() {
        let (c, b) = r.expect("every chunk finishes");
        let base = changes.len();
        bounds.extend(b.into_iter().map(|x| x + base));
        changes.extend(c);
    }
    bounds.push(changes.len());
    Ok(History {
        commits,
        changes,
        bounds,
    })
}

struct Walker<'a> {
    reader: Reader<'a>,
    ign: Ignores,
    /// ignore-file blob id -> (local id, parsed rule ids)
    ign_files: FastMap<Oid, (u32, Vec<u32>)>,
    /// recently read trees (current and previous generation): a commit's old
    /// side is usually the previous commit's new side
    trees: [FastMap<Oid, Obj>; 2],
    tree_bytes: usize,
    blobs: &'a BlobCache,
    excluded: &'a [bool],
    acc: Vec<i64>,
    touched: Vec<LangId>,
}

impl Walker<'_> {
    fn flush(&mut self, out: &mut Vec<(LangId, i64)>) {
        for &l in &self.touched {
            let v = std::mem::take(&mut self.acc[l as usize]);
            if v != 0 {
                out.push((l, v));
            }
        }
        self.touched.clear();
    }

    #[inline]
    fn add(&mut self, lang: LangId, lines: i64) {
        let slot = &mut self.acc[lang as usize];
        if *slot == 0 && !self.touched.contains(&lang) {
            self.touched.push(lang);
        }
        *slot += lines;
    }

    fn ignore_file(&mut self, oid: Oid) -> Result<u32> {
        if let Some((id, _)) = self.ign_files.get(&oid) {
            return Ok(*id);
        }
        let obj = self.reader.read_kind(&oid, Kind::Blob)?;
        let rules = self.ign.parse(&obj.data);
        let id = self.ign_files.len() as u32 + 1;
        self.ign_files.insert(oid, (id, rules));
        Ok(id)
    }

    fn tree(&mut self, oid: Oid) -> Result<Obj> {
        if let Some(t) = self.trees[0].get(&oid) {
            return Ok(t.clone());
        }
        let t = match self.trees[1].remove(&oid) {
            Some(t) => t,
            None => self.reader.read_kind(&oid, Kind::Tree)?,
        };
        if self.tree_bytes > 2 << 20 {
            self.trees.swap(0, 1);
            self.trees[0].clear();
            self.tree_bytes = 0;
        }
        self.tree_bytes += t.data.len();
        self.trees[0].insert(oid, t.clone());
        Ok(t)
    }

    /// Loads a tree and works out the ignore context for its entries.
    fn open_dir(&mut self, oid: Oid, inherited: CtxId) -> Result<(Obj, CtxId)> {
        let tree = self.tree(oid)?;
        let mut files = [None, None];
        for e in TreeIter::new(&tree.data) {
            if e.name.first() != Some(&b'.') {
                // dot-names sort before letters; stop once past them
                if e.name.first().is_some_and(|&c| c > b'.') {
                    break;
                }
                continue;
            }
            if !e.is_file() {
                continue;
            }
            match e.name {
                b".gitignore" => files[0] = Some(e.oid()),
                b".ignore" => files[1] = Some(e.oid()),
                _ => {}
            }
        }
        if files == [None, None] {
            return Ok((tree, inherited));
        }
        let mut ids = [0u32; 2];
        for i in 0..2 {
            if let Some(o) = files[i] {
                ids[i] = self.ignore_file(o)?;
            }
        }
        let empty: Vec<u32> = Vec::new();
        let r0 = files[0]
            .map(|o| &self.ign_files[&o].1)
            .unwrap_or(&empty)
            .clone();
        let r1 = files[1]
            .map(|o| &self.ign_files[&o].1)
            .unwrap_or(&empty)
            .clone();
        let ctx = self
            .ign
            .with_files(inherited, [(ids[0], &r0), (ids[1], &r1)]);
        Ok((tree, ctx))
    }

    fn diff_dir(&mut self, old: Option<(Oid, CtxId)>, new: Option<(Oid, CtxId)>) -> Result<()> {
        let (old_tree, old_ctx) = match old {
            Some((oid, inh)) => {
                let (t, c) = self.open_dir(oid, inh)?;
                (Some(t), c)
            }
            None => (None, ignore::EMPTY),
        };
        let (new_tree, new_ctx) = match new {
            Some((oid, inh)) => {
                let (t, c) = self.open_dir(oid, inh)?;
                (Some(t), c)
            }
            None => (None, ignore::EMPTY),
        };
        let same_ctx = old_tree.is_some() && new_tree.is_some() && old_ctx == new_ctx;
        let empty: &[u8] = &[];
        let mut a = TreeIter::new(old_tree.as_ref().map_or(empty, |t| &t.data[..]));
        let mut b = TreeIter::new(new_tree.as_ref().map_or(empty, |t| &t.data[..]));
        let mut ea = a.next();
        let mut eb = b.next();
        loop {
            match (ea, eb) {
                (None, None) => break,
                (Some(x), None) => {
                    self.entry(old_ctx, &x, -1)?;
                    ea = a.next();
                }
                (None, Some(y)) => {
                    self.entry(new_ctx, &y, 1)?;
                    eb = b.next();
                }
                (Some(x), Some(y)) => match git::tree_order(&x, &y) {
                    std::cmp::Ordering::Less => {
                        self.entry(old_ctx, &x, -1)?;
                        ea = a.next();
                    }
                    std::cmp::Ordering::Greater => {
                        self.entry(new_ctx, &y, 1)?;
                        eb = b.next();
                    }
                    std::cmp::Ordering::Equal => {
                        let same = x.oid == y.oid && x.mode == y.mode;
                        if !(same && same_ctx) {
                            if x.is_tree() && y.is_tree() {
                                let io = self.ign.ignored(old_ctx, x.name, true);
                                let inn = self.ign.ignored(new_ctx, y.name, true);
                                let co = (!io).then(|| self.ign.descend(old_ctx, x.name));
                                let cn = (!inn).then(|| self.ign.descend(new_ctx, y.name));
                                if !(same && co == cn) {
                                    self.diff_dir(
                                        co.map(|c| (x.oid(), c)),
                                        cn.map(|c| (y.oid(), c)),
                                    )?;
                                }
                            } else if same
                                && self.ign.ignored(old_ctx, x.name, false)
                                    == self.ign.ignored(new_ctx, y.name, false)
                            {
                                // same file, same ignore verdict: nothing changes
                            } else {
                                self.entry(old_ctx, &x, -1)?;
                                self.entry(new_ctx, &y, 1)?;
                            }
                        }
                        ea = a.next();
                        eb = b.next();
                    }
                },
            }
        }
        Ok(())
    }

    fn entry(&mut self, ctx: CtxId, e: &git::Entry, sign: i64) -> Result<()> {
        if e.is_tree() {
            if self.ign.ignored(ctx, e.name, true) {
                return Ok(());
            }
            let child = self.ign.descend(ctx, e.name);
            let side = Some((e.oid(), child));
            return if sign < 0 {
                self.diff_dir(side, None)
            } else {
                self.diff_dir(None, side)
            };
        }
        if !e.is_file() || self.ign.ignored(ctx, e.name, false) {
            return Ok(());
        }
        let lang = match lang::by_name(e.name) {
            ByName::Lang(l) => {
                if self.excluded[l as usize] {
                    return Ok(());
                }
                l
            }
            ByName::NeedsShebang => {
                let info = self.blob(e.oid())?;
                if info.shebang == NO_LANG || self.excluded[info.shebang as usize] {
                    return Ok(());
                }
                self.add(info.shebang, sign * info.lines as i64);
                return Ok(());
            }
            ByName::Unknown => return Ok(()),
        };
        let info = self.blob(e.oid())?;
        if info.lines > 0 {
            self.add(lang, sign * info.lines as i64);
        }
        Ok(())
    }

    fn blob(&mut self, oid: Oid) -> Result<BlobInfo> {
        if let Some(i) = self.blobs.shard(&oid).lock().unwrap().get(&oid) {
            return Ok(*i);
        }
        let obj = self.reader.read_kind(&oid, Kind::Blob)?;
        let info = blob_info(&obj.data);
        self.blobs.shard(&oid).lock().unwrap().insert(oid, info);
        Ok(info)
    }
}

fn blob_info(data: &[u8]) -> BlobInfo {
    // git's binary heuristic: a NUL byte in the first 8000 bytes
    if data[..data.len().min(8000)].contains(&0) {
        return BlobInfo {
            lines: 0,
            shebang: NO_LANG,
        };
    }
    BlobInfo {
        lines: count_lines(data),
        shebang: lang::by_shebang(data).unwrap_or(NO_LANG),
    }
}

pub fn count_lines(data: &[u8]) -> u32 {
    if data.is_empty() {
        return 0;
    }
    let mut n = 0usize;
    let mut chunks = data.chunks_exact(32);
    for c in &mut chunks {
        n += c.iter().filter(|&&b| b == b'\n').count();
    }
    n += chunks.remainder().iter().filter(|&&b| b == b'\n').count();
    if data[data.len() - 1] != b'\n' {
        n += 1;
    }
    n as u32
}

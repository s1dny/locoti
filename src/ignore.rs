//! `.gitignore` / `.ignore` matching against tree entries.
//!
//! A directory's rules are interned as a *context*: the ordered list of rules
//! that can still match something inside it. Rules are interned by content, and
//! anchored rules that cannot reach a subdirectory are dropped on the way down,
//! so unrelated edits to an ignore file leave most directories' contexts
//! unchanged and their subtrees can be skipped while diffing.

use crate::hash::FastMap;

pub type CtxId = u32;
pub const EMPTY: CtxId = 0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// No slash: matches an entry name at any depth.
    Base,
    /// Slash-separated literal/glob segments relative to the ignore file.
    Anchored,
    /// Contains `**` segments: matched against the path relative to the file.
    Deep,
}

struct Rule {
    shape: Shape,
    negated: bool,
    dir_only: bool,
    pattern: Box<[u8]>,
    segments: Vec<Box<[u8]>>,
    /// how the pattern (or last segment) matches a single name
    name_match: NameMatch,
}

#[derive(Clone)]
enum NameMatch {
    Literal(Box<[u8]>),
    /// `*suffix`
    Suffix(Box<[u8]>),
    Glob(Box<[u8]>),
}

impl NameMatch {
    fn new(p: &[u8]) -> NameMatch {
        let special = |c: &u8| matches!(c, b'*' | b'?' | b'[' | b'\\');
        if !p.iter().any(special) {
            NameMatch::Literal(p.into())
        } else if p[0] == b'*' && !p[1..].iter().any(special) {
            NameMatch::Suffix(p[1..].into())
        } else {
            NameMatch::Glob(p.into())
        }
    }

    #[inline]
    fn matches(&self, name: &[u8]) -> bool {
        match self {
            NameMatch::Literal(l) => &l[..] == name,
            NameMatch::Suffix(s) => name.ends_with(s),
            NameMatch::Glob(g) => glob(g, name),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Active {
    rule: u32,
    /// Base: unused. Anchored: index of the next segment. Deep: prefix id.
    state: u32,
}

struct Ctx {
    rules: Box<[Active]>,
    /// Nothing about this context depends on which subdirectory we enter.
    stable: bool,
    /// Rules that can match an entry of this directory, split for speed:
    /// literal names map to their positions in `rules` (ascending), the rest
    /// are checked in order.
    literal: FastMap<Box<[u8]>, Vec<u32>>,
    others: Vec<u32>,
}

pub struct Ignores {
    rules: Vec<Rule>,
    rule_ids: FastMap<(Box<[u8]>, bool, bool, u8), u32>,
    ctxs: Vec<Ctx>,
    ctx_ids: FastMap<Box<[Active]>, CtxId>,
    prefixes: Vec<Box<[u8]>>,
    prefix_ids: FastMap<Box<[u8]>, u32>,
    descend_cache: FastMap<(CtxId, Box<[u8]>), CtxId>,
    files_cache: FastMap<(CtxId, u32, u32), CtxId>,
    pub hidden: bool,
}

impl Ignores {
    pub fn new(hidden: bool) -> Self {
        let mut s = Ignores {
            rules: Vec::new(),
            rule_ids: FastMap::default(),
            ctxs: vec![Ctx {
                rules: Box::new([]),
                stable: true,
                literal: FastMap::default(),
                others: Vec::new(),
            }],
            ctx_ids: FastMap::default(),
            prefixes: vec![Box::new([])],
            prefix_ids: FastMap::default(),
            descend_cache: FastMap::default(),
            files_cache: FastMap::default(),
            hidden,
        };
        s.ctx_ids.insert(Box::new([]), EMPTY);
        s.prefix_ids.insert(Box::new([]), 0);
        s
    }

    /// Parses an ignore file into interned rule ids, in file order.
    pub fn parse(&mut self, text: &[u8]) -> Vec<u32> {
        let mut out = Vec::new();
        for raw in text.split(|&b| b == b'\n') {
            if let Some(id) = self.parse_line(raw) {
                out.push(id);
            }
        }
        out
    }

    fn parse_line(&mut self, raw: &[u8]) -> Option<u32> {
        let mut line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line.is_empty() || line[0] == b'#' {
            return None;
        }
        // trailing unescaped spaces are ignored
        while !line.is_empty()
            && line[line.len() - 1] == b' '
            && !(line.len() >= 2 && line[line.len() - 2] == b'\\')
        {
            line = &line[..line.len() - 1];
        }
        let negated = line.first() == Some(&b'!');
        if negated {
            line = &line[1..];
        }
        let dir_only = line.last() == Some(&b'/');
        if dir_only {
            line = &line[..line.len() - 1];
        }
        if line.is_empty() {
            return None;
        }
        let anchored = line.contains(&b'/');
        let mut pat = line.strip_prefix(b"/").unwrap_or(line);
        let mut shape = if anchored {
            Shape::Anchored
        } else {
            Shape::Base
        };
        if anchored {
            if let Some(rest) = pat.strip_prefix(b"**/")
                && !rest.contains(&b'/')
                && !rest.is_empty()
            {
                pat = rest;
                shape = Shape::Base;
            }
            if shape == Shape::Anchored && pat.split(|&b| b == b'/').any(|s| s == b"**") {
                shape = Shape::Deep;
            }
        }
        if pat.is_empty() {
            return None;
        }
        let key = (Box::<[u8]>::from(pat), negated, dir_only, shape as u8);
        if let Some(&id) = self.rule_ids.get(&key) {
            return Some(id);
        }
        let segments: Vec<Box<[u8]>> = if shape == Shape::Anchored {
            pat.split(|&b| b == b'/').map(Box::from).collect()
        } else {
            Vec::new()
        };
        let name_match = match shape {
            Shape::Base => NameMatch::new(pat),
            Shape::Anchored => NameMatch::new(segments.last().unwrap()),
            Shape::Deep => NameMatch::Glob(pat.into()),
        };
        let id = self.rules.len() as u32;
        self.rules.push(Rule {
            shape,
            negated,
            dir_only,
            pattern: key.0.clone(),
            segments,
            name_match,
        });
        self.rule_ids.insert(key, id);
        Some(id)
    }

    fn intern(&mut self, rules: Vec<Active>) -> CtxId {
        if rules.is_empty() {
            return EMPTY;
        }
        if let Some(&id) = self.ctx_ids.get(rules.as_slice()) {
            return id;
        }
        let stable = rules
            .iter()
            .all(|a| self.rules[a.rule as usize].shape == Shape::Base);
        let mut literal: FastMap<Box<[u8]>, Vec<u32>> = FastMap::default();
        let mut others = Vec::new();
        for (pos, a) in rules.iter().enumerate() {
            let rule = &self.rules[a.rule as usize];
            let here = match rule.shape {
                Shape::Base | Shape::Deep => true,
                Shape::Anchored => a.state as usize + 1 == rule.segments.len(),
            };
            if !here {
                continue;
            }
            match (&rule.name_match, rule.shape) {
                (NameMatch::Literal(l), Shape::Base | Shape::Anchored) => {
                    literal.entry(l.clone()).or_default().push(pos as u32)
                }
                _ => others.push(pos as u32),
            }
        }
        let id = self.ctxs.len() as CtxId;
        let rules: Box<[Active]> = rules.into();
        self.ctxs.push(Ctx {
            rules: rules.clone(),
            stable,
            literal,
            others,
        });
        self.ctx_ids.insert(rules, id);
        id
    }

    fn prefix_id(&mut self, p: Vec<u8>) -> u32 {
        if let Some(&id) = self.prefix_ids.get(p.as_slice()) {
            return id;
        }
        let id = self.prefixes.len() as u32;
        let p: Box<[u8]> = p.into();
        self.prefixes.push(p.clone());
        self.prefix_ids.insert(p, id);
        id
    }

    /// Adds the rules of a directory's own ignore files (`.gitignore` first,
    /// then `.ignore`, which takes precedence). Keys are caller-chosen ids for
    /// the parsed files.
    pub fn with_files(&mut self, ctx: CtxId, files: [(u32, &[u32]); 2]) -> CtxId {
        let key = (ctx, files[0].0, files[1].0);
        if let Some(&id) = self.files_cache.get(&key) {
            return id;
        }
        let mut list = self.ctxs[ctx as usize].rules.to_vec();
        for (_, rules) in files {
            for &r in rules {
                list.push(Active { rule: r, state: 0 });
            }
        }
        let id = self.intern(list);
        self.files_cache.insert(key, id);
        id
    }

    /// The context inherited by subdirectory `name` of a directory with `ctx`.
    pub fn descend(&mut self, ctx: CtxId, name: &[u8]) -> CtxId {
        if self.ctxs[ctx as usize].stable {
            return ctx;
        }
        if let Some(&id) = self.descend_cache.get(&(ctx, Box::from(name))) {
            return id;
        }
        let src = self.ctxs[ctx as usize].rules.clone();
        let mut list = Vec::with_capacity(src.len());
        for a in src.iter() {
            let rule = &self.rules[a.rule as usize];
            match rule.shape {
                Shape::Base => list.push(*a),
                Shape::Anchored => {
                    let i = a.state as usize;
                    if i + 1 < rule.segments.len() && wildmatch(&rule.segments[i], name) {
                        list.push(Active {
                            rule: a.rule,
                            state: a.state + 1,
                        });
                    }
                }
                Shape::Deep => {
                    let mut p = self.prefixes[a.state as usize].to_vec();
                    p.extend_from_slice(name);
                    p.push(b'/');
                    let state = self.prefix_id(p);
                    list.push(Active {
                        rule: a.rule,
                        state,
                    });
                }
            }
        }
        let id = self.intern(list);
        self.descend_cache.insert((ctx, Box::from(name)), id);
        id
    }

    /// Whether entry `name` in a directory with context `ctx` is ignored.
    pub fn ignored(&self, ctx: CtxId, name: &[u8], is_dir: bool) -> bool {
        if name.first() == Some(&b'.') && (!self.hidden || name == b".git") {
            return true;
        }
        if is_dir && name == b"target" {
            return true;
        }
        if ctx == EMPTY {
            return false;
        }
        let c = &self.ctxs[ctx as usize];
        let mut best: Option<u32> = None;
        if let Some(list) = c.literal.get(name) {
            best =
                list.iter().rev().copied().find(|&pos| {
                    is_dir || !self.rules[c.rules[pos as usize].rule as usize].dir_only
                });
        }
        for &pos in c.others.iter().rev() {
            if best.is_some_and(|b| pos < b) {
                break;
            }
            let a = c.rules[pos as usize];
            let rule = &self.rules[a.rule as usize];
            if rule.dir_only && !is_dir {
                continue;
            }
            let hit = match rule.shape {
                Shape::Deep => {
                    let mut path = self.prefixes[a.state as usize].to_vec();
                    path.extend_from_slice(name);
                    glob(&rule.pattern, &path)
                }
                _ => rule.name_match.matches(name),
            };
            if hit {
                best = Some(pos);
                break;
            }
        }
        best.is_some_and(|pos| !self.rules[c.rules[pos as usize].rule as usize].negated)
    }
}

/// gitignore-style glob: `*` and `?` stop at `/`, `**` as a whole segment
/// spans directories, `[...]` classes, and `\` escapes.
pub fn wildmatch(p: &[u8], t: &[u8]) -> bool {
    // fast paths for the overwhelmingly common shapes
    if !p.iter().any(|&c| matches!(c, b'*' | b'?' | b'[' | b'\\')) {
        return p == t;
    }
    if p[0] == b'*'
        && !p[1..]
            .iter()
            .any(|&c| matches!(c, b'*' | b'?' | b'[' | b'\\' | b'/'))
    {
        return !t.contains(&b'/') && t.ends_with(&p[1..]);
    }
    glob(p, t)
}

fn glob(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0, 0);
    while pi < p.len() {
        match p[pi] {
            b'*' => {
                let double = p.get(pi + 1) == Some(&b'*');
                if double
                    && (pi == 0 || p[pi - 1] == b'/')
                    && (pi + 2 == p.len() || p[pi + 2] == b'/')
                {
                    if pi + 2 == p.len() {
                        return true;
                    }
                    let rest = &p[pi + 3..];
                    let mut k = ti;
                    loop {
                        if glob(rest, &t[k..]) {
                            return true;
                        }
                        match t[k..].iter().position(|&c| c == b'/') {
                            Some(j) => k += j + 1,
                            None => return false,
                        }
                    }
                }
                while pi < p.len() && p[pi] == b'*' {
                    pi += 1;
                }
                let rest = &p[pi..];
                let mut k = ti;
                loop {
                    if glob(rest, &t[k..]) {
                        return true;
                    }
                    if k >= t.len() || t[k] == b'/' {
                        return false;
                    }
                    k += 1;
                }
            }
            b'?' => {
                if ti >= t.len() || t[ti] == b'/' {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
            b'[' => {
                let Some(c) = t.get(ti).copied() else {
                    return false;
                };
                match class(&p[pi..], c) {
                    Some((matched, used)) => {
                        if !matched || c == b'/' {
                            return false;
                        }
                        pi += used;
                        ti += 1;
                    }
                    None => {
                        // unterminated class: literal '['
                        if c != b'[' {
                            return false;
                        }
                        pi += 1;
                        ti += 1;
                    }
                }
            }
            b'\\' if pi + 1 < p.len() => {
                if t.get(ti) != Some(&p[pi + 1]) {
                    return false;
                }
                pi += 2;
                ti += 1;
            }
            c => {
                if t.get(ti) != Some(&c) {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
        }
    }
    ti == t.len()
}

/// Matches `c` against a `[...]` class at the start of `p`; returns whether it
/// matched and how many pattern bytes the class used.
fn class(p: &[u8], c: u8) -> Option<(bool, usize)> {
    let mut i = 1;
    let negate = matches!(p.get(i), Some(b'!') | Some(b'^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        let mut lo = *p.get(i)?;
        if lo == b']' && !first {
            return Some((matched != negate, i + 1));
        }
        first = false;
        if lo == b'\\' {
            i += 1;
            lo = *p.get(i)?;
        }
        if p.get(i + 1) == Some(&b'-') && p.get(i + 2).is_some_and(|&h| h != b']') {
            let mut hi = p[i + 2];
            i += 2;
            if hi == b'\\' {
                i += 1;
                hi = *p.get(i)?;
            }
            if lo <= c && c <= hi {
                matched = true;
            }
        } else if lo == c {
            matched = true;
        }
        i += 1;
    }
}

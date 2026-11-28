//! Read-only access to a git repository's object database: repository
//! discovery, refs, loose objects, pack files with delta resolution, and
//! commit/tree parsing.

use crate::hash::FastSet;
use crate::inflate::Inflater;
use crate::{Error, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Oid(pub [u8; 20]);

impl Oid {
    pub fn from_hex(hex: &[u8]) -> Option<Oid> {
        if hex.len() != 40 {
            return None;
        }
        let mut out = [0u8; 20];
        for i in 0..20 {
            out[i] = (nibble(hex[2 * i])? << 4) | nibble(hex[2 * i + 1])?;
        }
        Some(Oid(out))
    }

    pub fn hex(&self) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut s = String::with_capacity(40);
        for b in self.0 {
            s.push(DIGITS[(b >> 4) as usize] as char);
            s.push(DIGITS[(b & 15) as usize] as char);
        }
        s
    }
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

impl std::fmt::Debug for Oid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.hex())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Commit,
    Tree,
    Blob,
    Tag,
}

impl Kind {
    fn from_pack(t: u8) -> Option<Kind> {
        match t {
            1 => Some(Kind::Commit),
            2 => Some(Kind::Tree),
            3 => Some(Kind::Blob),
            4 => Some(Kind::Tag),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct Obj {
    pub kind: Kind,
    pub data: Rc<Vec<u8>>,
}

// ---------------------------------------------------------------------------
// Memory-mapped files

pub struct Map {
    ptr: *const u8,
    len: usize,
    #[cfg(not(unix))]
    _owned: Vec<u8>,
}

// SAFETY: the mapping is read-only and never mutated after creation.
unsafe impl Send for Map {}
unsafe impl Sync for Map {}

#[cfg(unix)]
mod sys {
    use std::ffi::c_void;
    unsafe extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            off: i64,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> i32;
    }
    pub const PROT_READ: i32 = 1;
    pub const MAP_PRIVATE: i32 = 2;
}

impl Map {
    pub fn open(path: &Path) -> Result<Map> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let file = fs::File::open(path).map_err(|e| Error::io(path, e))?;
            let len = file.metadata().map_err(|e| Error::io(path, e))?.len() as usize;
            if len == 0 {
                return Ok(Map {
                    ptr: std::ptr::NonNull::<u8>::dangling().as_ptr(),
                    len: 0,
                });
            }
            // SAFETY: valid fd, read-only private mapping of the whole file.
            let ptr = unsafe {
                sys::mmap(
                    std::ptr::null_mut(),
                    len,
                    sys::PROT_READ,
                    sys::MAP_PRIVATE,
                    file.as_raw_fd(),
                    0,
                )
            };
            if ptr as isize == -1 {
                bail!("failed to map {}", path.display());
            }
            Ok(Map {
                ptr: ptr as *const u8,
                len,
            })
        }
        #[cfg(not(unix))]
        {
            let owned = fs::read(path).map_err(|e| Error::io(path, e))?;
            Ok(Map {
                ptr: owned.as_ptr(),
                len: owned.len(),
                _owned: owned,
            })
        }
    }

    #[inline]
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: ptr/len describe a live mapping (or a dangling pointer with len 0).
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.len > 0 {
            // SAFETY: unmapping exactly what was mapped.
            unsafe { sys::munmap(self.ptr as *mut _, self.len) };
        }
    }
}

// ---------------------------------------------------------------------------
// Pack files

struct Pack {
    data: Map,
    idx: Map,
    count: usize,
}

impl Pack {
    fn open(idx_path: &Path) -> Result<Pack> {
        let idx = Map::open(idx_path)?;
        let data = Map::open(&idx_path.with_extension("pack"))?;
        let b = idx.bytes();
        if b.len() < 8 + 1024 || b[..4] != [0xff, b't', b'O', b'c'] || b[4..8] != [0, 0, 0, 2] {
            bail!("unsupported pack index {}", idx_path.display());
        }
        let count = be32(&b[8 + 255 * 4..]) as usize;
        if b.len() < 8 + 1024 + count * 28 {
            bail!("truncated pack index {}", idx_path.display());
        }
        let d = data.bytes();
        if d.len() < 12 || &d[..4] != b"PACK" {
            bail!("bad pack file for {}", idx_path.display());
        }
        Ok(Pack { data, idx, count })
    }

    #[inline]
    fn oid_at(&self, i: usize) -> &[u8] {
        let off = 8 + 1024 + i * 20;
        &self.idx.bytes()[off..off + 20]
    }

    fn range(&self, first: u8) -> (usize, usize) {
        let b = self.idx.bytes();
        let hi = be32(&b[8 + first as usize * 4..]) as usize;
        let lo = if first == 0 {
            0
        } else {
            be32(&b[8 + (first as usize - 1) * 4..]) as usize
        };
        (lo, hi)
    }

    fn find(&self, oid: &Oid) -> Option<u64> {
        let (mut lo, mut hi) = self.range(oid.0[0]);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.oid_at(mid).cmp(&oid.0[..]) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(self.offset_at(mid)),
            }
        }
        None
    }

    fn offset_at(&self, i: usize) -> u64 {
        let b = self.idx.bytes();
        let base32 = 8 + 1024 + self.count * 24;
        let v = be32(&b[base32 + i * 4..]);
        if v & 0x8000_0000 == 0 {
            v as u64
        } else {
            let base64 = base32 + self.count * 4;
            let j = (v & 0x7fff_ffff) as usize;
            u64::from_be_bytes(b[base64 + j * 8..base64 + j * 8 + 8].try_into().unwrap())
        }
    }

    /// Calls `f` for every object id in this pack starting with `prefix`.
    fn for_prefix(&self, prefix: &[u8], odd: Option<u8>, f: &mut impl FnMut(Oid)) {
        let (mut lo, hi) = self.range(prefix[0]);
        // lower bound
        let mut h = hi;
        while lo < h {
            let mid = (lo + h) / 2;
            if &self.oid_at(mid)[..prefix.len()] < prefix {
                lo = mid + 1;
            } else {
                h = mid;
            }
        }
        for i in lo..hi {
            let o = self.oid_at(i);
            if &o[..prefix.len()] != prefix {
                break;
            }
            if let Some(n) = odd
                && o[prefix.len()] >> 4 != n
            {
                continue;
            }
            f(Oid(o.try_into().unwrap()));
        }
    }
}

#[inline]
fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

// ---------------------------------------------------------------------------
// Object database

pub struct Odb {
    packs: Vec<Pack>,
    loose_dirs: Vec<PathBuf>,
    loose: FastSet<Oid>,
}

enum Loc {
    Pack(u32, u64),
    Loose(usize),
}

impl Odb {
    fn open(objects: &Path) -> Result<Odb> {
        let mut dirs = vec![objects.to_path_buf()];
        // alternates (one level of nesting is plenty in practice)
        let mut i = 0;
        while i < dirs.len() && i < 8 {
            if let Ok(text) = fs::read_to_string(dirs[i].join("info/alternates")) {
                for line in text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                {
                    let p = Path::new(line);
                    dirs.push(if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        dirs[i].join(p)
                    });
                }
            }
            i += 1;
        }

        let mut packs = Vec::new();
        let mut loose = FastSet::default();
        for dir in &dirs {
            if let Ok(rd) = fs::read_dir(dir.join("pack")) {
                let mut idxs: Vec<(std::time::SystemTime, PathBuf)> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "idx"))
                    .map(|p| {
                        (
                            fs::metadata(&p)
                                .and_then(|m| m.modified())
                                .unwrap_or(std::time::UNIX_EPOCH),
                            p,
                        )
                    })
                    .collect();
                // newest first: recent objects are the most likely to be looked up
                idxs.sort_by(|a, b| b.0.cmp(&a.0));
                for (_, p) in idxs {
                    if p.with_extension("pack").exists() {
                        packs.push(Pack::open(&p)?);
                    }
                }
            }
            for hi in 0..256u32 {
                let sub = dir.join(format!("{hi:02x}"));
                let Ok(rd) = fs::read_dir(&sub) else { continue };
                for e in rd.flatten() {
                    let name = e.file_name();
                    let name = name.as_encoded_bytes();
                    if name.len() != 38 {
                        continue;
                    }
                    let mut hex = [0u8; 40];
                    hex[..2].copy_from_slice(format!("{hi:02x}").as_bytes());
                    hex[2..].copy_from_slice(name);
                    if let Some(oid) = Oid::from_hex(&hex) {
                        loose.insert(oid);
                    }
                }
            }
        }
        Ok(Odb {
            packs,
            loose_dirs: dirs,
            loose,
        })
    }

    /// Total size of all pack files.
    pub fn packed_bytes(&self) -> usize {
        self.packs.iter().map(|p| p.data.bytes().len()).sum()
    }

    fn locate(&self, oid: &Oid) -> Option<Loc> {
        for (i, p) in self.packs.iter().enumerate() {
            if let Some(off) = p.find(oid) {
                return Some(Loc::Pack(i as u32, off));
            }
        }
        if self.loose.contains(oid) {
            let hex = oid.hex();
            for (i, d) in self.loose_dirs.iter().enumerate() {
                if d.join(&hex[..2]).join(&hex[2..]).exists() {
                    return Some(Loc::Loose(i));
                }
            }
        }
        None
    }

    /// All object ids beginning with the given hex prefix.
    pub fn find_prefix(&self, hex: &str) -> Vec<Oid> {
        let bytes = hex.as_bytes();
        let mut prefix = Vec::new();
        for pair in bytes.chunks(2) {
            if pair.len() == 2 {
                match (nibble(pair[0]), nibble(pair[1])) {
                    (Some(a), Some(b)) => prefix.push(a << 4 | b),
                    _ => return Vec::new(),
                }
            }
        }
        let odd = if bytes.len() % 2 == 1 {
            nibble(bytes[bytes.len() - 1])
        } else {
            None
        };
        if prefix.is_empty() || (bytes.len() % 2 == 1 && odd.is_none()) {
            return Vec::new();
        }
        let mut out = FastSet::default();
        for p in &self.packs {
            p.for_prefix(&prefix, odd, &mut |o| {
                out.insert(o);
            });
        }
        for o in &self.loose {
            if o.hex().starts_with(&hex.to_ascii_lowercase()) {
                out.insert(*o);
            }
        }
        out.into_iter().collect()
    }
}

// ---------------------------------------------------------------------------
// Per-thread object reader with a delta-base cache

struct Slot {
    pack: u32,
    off: u64,
    obj: Obj,
}

struct DeltaCache {
    slots: Vec<Option<Slot>>,
    bytes: usize,
    budget: usize,
    cursor: usize,
}

impl DeltaCache {
    fn new(budget: usize) -> Self {
        let mut slots = Vec::new();
        slots.resize_with(8192, || None);
        DeltaCache {
            slots,
            bytes: 0,
            budget,
            cursor: 0,
        }
    }

    #[inline]
    fn index(&self, pack: u32, off: u64) -> usize {
        ((off.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ pack as u64) >> 51) as usize
            & (self.slots.len() - 1)
    }

    fn get(&self, pack: u32, off: u64) -> Option<Obj> {
        match &self.slots[self.index(pack, off)] {
            Some(s) if s.pack == pack && s.off == off => Some(s.obj.clone()),
            _ => None,
        }
    }

    fn put(&mut self, pack: u32, off: u64, obj: &Obj) {
        let size = obj.data.len();
        if size > self.budget / 8 {
            return;
        }
        let i = self.index(pack, off);
        if let Some(old) = self.slots[i].take() {
            self.bytes -= old.obj.data.len();
        }
        self.bytes += size;
        self.slots[i] = Some(Slot {
            pack,
            off,
            obj: obj.clone(),
        });
        while self.bytes > self.budget {
            self.cursor = (self.cursor + 1) & (self.slots.len() - 1);
            if self.cursor != i
                && let Some(old) = self.slots[self.cursor].take()
            {
                self.bytes -= old.obj.data.len();
            }
        }
    }
}

pub struct Reader<'a> {
    odb: &'a Odb,
    inf: Inflater,
    cache: DeltaCache,
    chain: Vec<(u64, usize, usize)>,
}

impl<'a> Reader<'a> {
    pub fn new(odb: &'a Odb, cache_bytes: usize) -> Self {
        Reader {
            odb,
            inf: Inflater::default(),
            cache: DeltaCache::new(cache_bytes),
            chain: Vec::new(),
        }
    }

    pub fn read(&mut self, oid: &Oid) -> Result<Obj> {
        match self.odb.locate(oid) {
            Some(Loc::Pack(p, off)) => self.read_packed(p, off),
            Some(Loc::Loose(d)) => self.read_loose(d, oid),
            None => bail!("object {} is missing", oid.hex()),
        }
    }

    pub fn read_kind(&mut self, oid: &Oid, kind: Kind) -> Result<Obj> {
        let obj = self.read(oid)?;
        if obj.kind != kind {
            bail!(
                "object {} is a {:?}, expected a {:?}",
                oid.hex(),
                obj.kind,
                kind
            );
        }
        Ok(obj)
    }

    fn read_loose(&mut self, dir: usize, oid: &Oid) -> Result<Obj> {
        let hex = oid.hex();
        let path = self.odb.loose_dirs[dir].join(&hex[..2]).join(&hex[2..]);
        let raw = fs::read(&path).map_err(|e| Error::io(&path, e))?;
        let data = self
            .inf
            .zlib(&raw, raw.len() * 3, usize::MAX)
            .map_err(|_| Error::msg(format!("corrupt loose object {hex}")))?;
        let nul = data
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| Error::msg(format!("corrupt loose object {hex}")))?;
        let kind = match &data[..data[..nul].iter().position(|&b| b == b' ').unwrap_or(nul)] {
            b"commit" => Kind::Commit,
            b"tree" => Kind::Tree,
            b"blob" => Kind::Blob,
            b"tag" => Kind::Tag,
            _ => bail!("unknown loose object type for {hex}"),
        };
        Ok(Obj {
            kind,
            data: Rc::new(data[nul + 1..].to_vec()),
        })
    }

    fn read_packed(&mut self, pack_id: u32, offset: u64) -> Result<Obj> {
        let odb = self.odb;
        let pack = &odb.packs[pack_id as usize];
        let data = pack.data.bytes();
        let mut chain = std::mem::take(&mut self.chain);
        chain.clear();
        let mut cur = offset;
        let base = loop {
            if let Some(hit) = self.cache.get(pack_id, cur) {
                break hit;
            }
            let (ty, size, mut p) = entry_header(data, cur as usize).ok_or_else(corrupt)?;
            match ty {
                1..=4 => {
                    let bytes = self
                        .inf
                        .zlib(data.get(p..).ok_or_else(corrupt)?, size, size)
                        .map_err(|_| corrupt())?;
                    if bytes.len() != size {
                        return Err(corrupt());
                    }
                    let obj = Obj {
                        kind: Kind::from_pack(ty).unwrap(),
                        data: Rc::new(bytes),
                    };
                    if !chain.is_empty() {
                        self.cache.put(pack_id, cur, &obj);
                    }
                    break obj;
                }
                6 => {
                    let mut c = *data.get(p).ok_or_else(corrupt)?;
                    p += 1;
                    let mut rel = (c & 127) as u64;
                    while c & 128 != 0 {
                        c = *data.get(p).ok_or_else(corrupt)?;
                        p += 1;
                        rel = ((rel + 1) << 7) | (c & 127) as u64;
                    }
                    chain.push((cur, p, size));
                    cur = cur.checked_sub(rel).ok_or_else(corrupt)?;
                }
                7 => {
                    let base_oid =
                        Oid(data.get(p..p + 20).ok_or_else(corrupt)?.try_into().unwrap());
                    chain.push((cur, p + 20, size));
                    match odb.locate(&base_oid) {
                        Some(Loc::Pack(bp, boff)) if bp == pack_id => cur = boff,
                        // base lives elsewhere; `self.chain` is empty here, so the
                        // nested read uses its own scratch vector
                        _ => break self.read(&base_oid)?,
                    }
                }
                _ => return Err(corrupt()),
            }
        };

        let mut obj = base;
        while let Some((off, p, size)) = chain.pop() {
            let delta = self
                .inf
                .zlib(&data[p..], size, size)
                .map_err(|_| corrupt())?;
            let out = apply_delta(&obj.data, &delta).ok_or_else(corrupt)?;
            obj = Obj {
                kind: obj.kind,
                data: Rc::new(out),
            };
            self.cache.put(pack_id, off, &obj);
        }
        self.chain = chain;
        Ok(obj)
    }
}

fn corrupt() -> Error {
    Error::msg("corrupt pack data".to_string())
}

fn entry_header(data: &[u8], mut p: usize) -> Option<(u8, usize, usize)> {
    let mut c = *data.get(p)?;
    p += 1;
    let ty = (c >> 4) & 7;
    let mut size = (c & 15) as usize;
    let mut shift = 4;
    while c & 128 != 0 {
        c = *data.get(p)?;
        p += 1;
        size |= ((c & 127) as usize) << shift;
        shift += 7;
    }
    Some((ty, size, p))
}

fn delta_varint(d: &[u8], p: &mut usize) -> Option<usize> {
    let mut v = 0usize;
    let mut shift = 0;
    loop {
        let c = *d.get(*p)?;
        *p += 1;
        v |= ((c & 127) as usize) << shift;
        shift += 7;
        if c & 128 == 0 {
            return Some(v);
        }
    }
}

fn apply_delta(base: &[u8], d: &[u8]) -> Option<Vec<u8>> {
    let mut p = 0;
    let src_size = delta_varint(d, &mut p)?;
    let dst_size = delta_varint(d, &mut p)?;
    if src_size != base.len() {
        return None;
    }
    let mut out = Vec::with_capacity(dst_size);
    while p < d.len() {
        let op = d[p];
        p += 1;
        if op & 0x80 != 0 {
            let mut off = 0usize;
            let mut len = 0usize;
            for i in 0..4 {
                if op & (1 << i) != 0 {
                    off |= (*d.get(p)? as usize) << (8 * i);
                    p += 1;
                }
            }
            for i in 0..3 {
                if op & (0x10 << i) != 0 {
                    len |= (*d.get(p)? as usize) << (8 * i);
                    p += 1;
                }
            }
            if len == 0 {
                len = 0x10000;
            }
            out.extend_from_slice(base.get(off..off.checked_add(len)?)?);
        } else if op != 0 {
            out.extend_from_slice(d.get(p..p + op as usize)?);
            p += op as usize;
        } else {
            return None;
        }
    }
    (out.len() == dst_size).then_some(out)
}

// ---------------------------------------------------------------------------
// Repository, refs and revisions

pub struct Repo {
    pub git_dir: PathBuf,
    common_dir: PathBuf,
    pub work_dir: Option<PathBuf>,
    pub odb: Odb,
    /// commits whose parents were cut off by a shallow clone
    pub shallow: FastSet<Oid>,
}

impl Repo {
    /// Finds the repository containing `start`, walking up like git does.
    pub fn discover(start: &Path) -> Result<Repo> {
        let start = fs::canonicalize(start).map_err(|e| Error::io(start, e))?;
        let mut dir = start.as_path();
        loop {
            let dot = dir.join(".git");
            if dot.is_dir() && is_git_dir(&dot) {
                return Repo::open(dot, Some(dir.to_path_buf()));
            }
            if dot.is_file() {
                let text = fs::read_to_string(&dot).map_err(|e| Error::io(&dot, e))?;
                if let Some(rest) = text.trim().strip_prefix("gitdir:") {
                    let p = Path::new(rest.trim());
                    let gd = if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        dir.join(p)
                    };
                    return Repo::open(gd, Some(dir.to_path_buf()));
                }
            }
            if is_git_dir(dir) {
                return Repo::open(dir.to_path_buf(), None);
            }
            match dir.parent() {
                Some(p) => dir = p,
                None => bail!("{} is not inside a git repository", start.display()),
            }
        }
    }

    fn open(git_dir: PathBuf, work_dir: Option<PathBuf>) -> Result<Repo> {
        let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
            Ok(s) => {
                let p = Path::new(s.trim());
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    git_dir.join(p)
                }
            }
            Err(_) => git_dir.clone(),
        };
        if let Ok(cfg) = fs::read_to_string(common_dir.join("config")) {
            let cfg = cfg.to_ascii_lowercase();
            if cfg.contains("objectformat = sha256") || cfg.contains("objectformat=sha256") {
                bail!("SHA-256 repositories are not supported");
            }
        }
        let odb = Odb::open(&common_dir.join("objects"))?;
        let shallow = fs::read_to_string(common_dir.join("shallow"))
            .map(|s| {
                s.lines()
                    .filter_map(|l| Oid::from_hex(l.trim().as_bytes()))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Repo {
            git_dir,
            common_dir,
            work_dir,
            odb,
            shallow,
        })
    }

    fn read_ref_file(&self, name: &str) -> Option<String> {
        let dir = if name.starts_with("refs/") {
            &self.common_dir
        } else {
            &self.git_dir
        };
        if let Ok(s) = fs::read_to_string(dir.join(name)) {
            return Some(s.trim().to_string());
        }
        let packed = fs::read_to_string(self.common_dir.join("packed-refs")).ok()?;
        for line in packed.lines() {
            if line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            if let Some((hex, r)) = line.split_once(' ')
                && r == name
            {
                return Some(hex.to_string());
            }
        }
        None
    }

    fn resolve_ref(&self, name: &str) -> Option<Oid> {
        let mut name = name.to_string();
        for _ in 0..10 {
            let v = self.read_ref_file(&name)?;
            match v.strip_prefix("ref:") {
                Some(target) => name = target.trim().to_string(),
                None => return Oid::from_hex(v.as_bytes()),
            }
        }
        None
    }

    /// Name of the branch HEAD points at, if any.
    pub fn head_branch(&self) -> Option<String> {
        let head = fs::read_to_string(self.git_dir.join("HEAD")).ok()?;
        head.trim()
            .strip_prefix("ref:")
            .map(|r| r.trim().trim_start_matches("refs/heads/").to_string())
    }

    /// Resolves a revision to a commit id. Handles refs, full and abbreviated
    /// ids natively; anything fancier is handed to `git rev-parse`.
    pub fn resolve(&self, rev: &str, reader: &mut Reader) -> Result<Oid> {
        let native = (|| {
            if let Some(oid) = Oid::from_hex(rev.as_bytes()) {
                return Some(oid);
            }
            for cand in [
                rev.to_string(),
                format!("refs/{rev}"),
                format!("refs/tags/{rev}"),
                format!("refs/heads/{rev}"),
                format!("refs/remotes/{rev}"),
                format!("refs/remotes/{rev}/HEAD"),
            ] {
                if let Some(o) = self.resolve_ref(&cand) {
                    return Some(o);
                }
            }
            if rev.len() >= 4 && rev.len() < 40 && rev.bytes().all(|c| c.is_ascii_hexdigit()) {
                let found = self.odb.find_prefix(rev);
                if found.len() == 1 {
                    return Some(found[0]);
                }
            }
            None
        })();
        let mut oid = match native {
            Some(o) => o,
            None if rev == "HEAD"
                && self.resolve_ref("HEAD").is_none()
                && fs::read_to_string(self.git_dir.join("HEAD"))
                    .is_ok_and(|h| h.starts_with("ref:")) =>
            {
                bail!("the repository has no commits yet")
            }
            None => self.rev_parse(rev)?,
        };
        // peel annotated tags
        for _ in 0..16 {
            let obj = reader.read(&oid)?;
            match obj.kind {
                Kind::Commit => return Ok(oid),
                Kind::Tag => {
                    let hex = obj
                        .data
                        .strip_prefix(b"object ")
                        .and_then(|r| r.get(..40))
                        .ok_or_else(|| Error::msg("malformed tag".into()))?;
                    oid = Oid::from_hex(hex).ok_or_else(|| Error::msg("malformed tag".into()))?;
                }
                k => bail!("{rev} points at a {k:?}, not a commit"),
            }
        }
        bail!("could not peel {rev} to a commit")
    }

    fn rev_parse(&self, rev: &str) -> Result<Oid> {
        let out = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&self.git_dir)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{rev}^{{commit}}"))
            .output();
        match out {
            Ok(o) if o.status.success() => {
                Oid::from_hex(String::from_utf8_lossy(&o.stdout).trim().as_bytes())
                    .ok_or_else(|| Error::msg(format!("unknown revision {rev}")))
            }
            _ => bail!("unknown revision {rev}"),
        }
    }
}

fn is_git_dir(p: &Path) -> bool {
    p.join("HEAD").is_file()
        && p.join("objects").is_dir()
        && (p.join("refs").is_dir() || p.join("commondir").is_file())
}

// ---------------------------------------------------------------------------
// Commits and trees

pub struct Commit {
    pub tree: Oid,
    pub parents: Vec<Oid>,
    pub time: i64,
}

pub fn parse_commit(data: &[u8]) -> Result<Commit> {
    let bad = || Error::msg("malformed commit".into());
    let mut tree = None;
    let mut parents = Vec::new();
    let mut time = 0;
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() {
            break;
        }
        if let Some(h) = line.strip_prefix(b"tree ") {
            tree = Oid::from_hex(h);
        } else if let Some(h) = line.strip_prefix(b"parent ") {
            parents.push(Oid::from_hex(h).ok_or_else(bad)?);
        } else if let Some(rest) = line.strip_prefix(b"committer ") {
            // "Name <email> 1700000000 +0100"
            let end = rest.iter().rposition(|&b| b == b'>').ok_or_else(bad)?;
            let mut fields = rest[end + 1..]
                .split(|&b| b == b' ')
                .filter(|f| !f.is_empty());
            let ts = fields.next().ok_or_else(bad)?;
            time = std::str::from_utf8(ts)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(bad)?;
        }
    }
    Ok(Commit {
        tree: tree.ok_or_else(bad)?,
        parents,
        time,
    })
}

#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub mode: u32,
    pub name: &'a [u8],
    pub oid: &'a [u8; 20],
}

pub const MODE_TREE: u32 = 0o040000;

impl Entry<'_> {
    #[inline]
    pub fn is_tree(&self) -> bool {
        self.mode == MODE_TREE
    }
    #[inline]
    pub fn is_file(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
    #[inline]
    pub fn oid(&self) -> Oid {
        Oid(*self.oid)
    }
}

pub struct TreeIter<'a> {
    data: &'a [u8],
}

impl<'a> TreeIter<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        TreeIter { data }
    }
}

impl<'a> Iterator for TreeIter<'a> {
    type Item = Entry<'a>;
    #[inline]
    fn next(&mut self) -> Option<Entry<'a>> {
        let d = self.data;
        let sp = d.iter().position(|&b| b == b' ')?;
        let mut mode = 0u32;
        for &c in &d[..sp] {
            mode = mode * 8 + (c.wrapping_sub(b'0')) as u32;
        }
        let rest = &d[sp + 1..];
        let nul = rest.iter().position(|&b| b == 0)?;
        let name = &rest[..nul];
        let oid: &[u8; 20] = rest.get(nul + 1..nul + 21)?.try_into().ok()?;
        self.data = &rest[nul + 21..];
        Some(Entry { mode, name, oid })
    }
}

/// Git's tree ordering: directories compare as if their name ended in '/'.
#[inline]
pub fn tree_order(a: &Entry, b: &Entry) -> std::cmp::Ordering {
    let n = a.name.len().min(b.name.len());
    match a.name[..n].cmp(&b.name[..n]) {
        std::cmp::Ordering::Equal => {}
        o => return o,
    }
    let ca = a
        .name
        .get(n)
        .copied()
        .unwrap_or(if a.is_tree() { b'/' } else { 0 });
    let cb = b
        .name
        .get(n)
        .copied()
        .unwrap_or(if b.is_tree() { b'/' } else { 0 });
    ca.cmp(&cb)
}

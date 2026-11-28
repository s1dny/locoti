//! A zlib/DEFLATE decoder tuned for many small git objects.
//!
//! Two-level Huffman tables (10-bit primary for literal/length, 8-bit for
//! distance), a 64-bit bit buffer refilled eight bytes at a time, and an output
//! buffer written through a raw pointer with slack so match copies can move
//! eight bytes per step.

use std::sync::OnceLock;

const LITLEN_BITS: u32 = 10;
const DIST_BITS: u32 = 8;
const CODELEN_BITS: u32 = 7;

// Table entry layout: value << 16 | extra << 8 | kind << 4 | bits
const K_INVALID: u32 = 0;
const K_LIT: u32 = 1;
const K_LEN: u32 = 2;
const K_END: u32 = 3;
const K_SUB: u32 = 4;
const K_DIST: u32 = 5;
const K_SYM: u32 = 6;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODELEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

#[derive(Debug)]
pub struct InflateError;

#[inline]
fn entry(value: u32, extra: u32, kind: u32) -> u32 {
    (value << 16) | (extra << 8) | (kind << 4)
}

fn litlen_entry(sym: u16) -> u32 {
    match sym {
        0..=255 => entry(sym as u32, 0, K_LIT),
        256 => entry(0, 0, K_END),
        257..=285 => {
            let i = (sym - 257) as usize;
            entry(LEN_BASE[i] as u32, LEN_EXTRA[i] as u32, K_LEN)
        }
        _ => entry(0, 0, K_INVALID),
    }
}

fn dist_entry(sym: u16) -> u32 {
    match sym {
        0..=29 => entry(
            DIST_BASE[sym as usize] as u32,
            DIST_EXTRA[sym as usize] as u32,
            K_DIST,
        ),
        _ => entry(0, 0, K_INVALID),
    }
}

fn sym_entry(sym: u16) -> u32 {
    entry(sym as u32, 0, K_SYM)
}

#[inline]
fn reverse(code: u32, len: u32) -> u32 {
    code.reverse_bits() >> (32 - len)
}

/// Builds a two-level canonical Huffman decode table.
fn build(
    table: &mut Vec<u32>,
    lens: &[u8],
    root: u32,
    make: fn(u16) -> u32,
) -> Result<(), InflateError> {
    let mut count = [0u16; 16];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut left: i32 = 1;
    let mut max_len = 0;
    for len in 1..16 {
        left <<= 1;
        left -= count[len] as i32;
        if left < 0 {
            return Err(InflateError);
        }
        if count[len] != 0 {
            max_len = len as u32;
        }
    }
    let mut offs = [0u16; 16];
    for len in 1..15 {
        offs[len + 1] = offs[len] + count[len];
    }
    let mut sorted = [0u16; 320];
    for (sym, &l) in lens.iter().enumerate() {
        if l != 0 {
            sorted[offs[l as usize] as usize] = sym as u16;
            offs[l as usize] += 1;
        }
    }

    table.clear();
    table.resize(1 << root, 0);
    let mut remaining = count;
    let mut code: u32 = 0;
    let mut idx = 0;
    let mut cur_prefix = u32::MAX;
    let mut sub_start = 0usize;
    let mut sub_bits = 0u32;
    for len in 1..=15u32 {
        for _ in 0..count[len as usize] {
            let e = make(sorted[idx]);
            idx += 1;
            if len <= root {
                let step = 1usize << len;
                let mut i = reverse(code, len) as usize;
                while i < (1 << root) {
                    table[i] = e | len;
                    i += step;
                }
            } else {
                let prefix = reverse(code >> (len - root), root);
                if prefix != cur_prefix {
                    let mut curr = len - root;
                    let mut space: i32 = 1 << curr;
                    while curr + root < max_len {
                        space -= remaining[(curr + root) as usize] as i32;
                        if space <= 0 {
                            break;
                        }
                        curr += 1;
                        space <<= 1;
                    }
                    sub_bits = curr;
                    sub_start = table.len();
                    table.resize(sub_start + (1 << sub_bits), 0);
                    table[prefix as usize] = entry(sub_start as u32, sub_bits, K_SUB) | root;
                    cur_prefix = prefix;
                }
                let l2 = len - root;
                let step = 1usize << l2;
                let mut i = reverse(code & ((1 << l2) - 1), l2) as usize;
                while i < (1 << sub_bits) {
                    table[sub_start + i] = e | l2;
                    i += step;
                }
            }
            remaining[len as usize] -= 1;
            code += 1;
        }
        code <<= 1;
    }
    Ok(())
}

struct FixedTables {
    litlen: Vec<u32>,
    dist: Vec<u32>,
}

fn fixed() -> &'static FixedTables {
    static FIXED: OnceLock<FixedTables> = OnceLock::new();
    FIXED.get_or_init(|| {
        let mut lens = [0u8; 288];
        lens[..144].fill(8);
        lens[144..256].fill(9);
        lens[256..280].fill(7);
        lens[280..].fill(8);
        let mut litlen = Vec::new();
        build(&mut litlen, &lens, LITLEN_BITS, litlen_entry).unwrap();
        let mut dist = Vec::new();
        build(&mut dist, &[5u8; 30], DIST_BITS, dist_entry).unwrap();
        FixedTables { litlen, dist }
    })
}

struct Bits<'a> {
    input: &'a [u8],
    pos: usize,
    buf: u64,
    cnt: u32,
    overrun: usize,
}

impl Bits<'_> {
    /// Guarantees at least 56 valid bits.
    #[inline(always)]
    fn refill(&mut self) {
        if self.pos + 8 <= self.input.len() {
            let w = u64::from_le_bytes(self.input[self.pos..self.pos + 8].try_into().unwrap());
            self.buf |= w << self.cnt;
            let bytes = (63 - self.cnt) >> 3;
            self.pos += bytes as usize;
            self.cnt += bytes * 8;
        } else {
            self.refill_slow();
        }
    }

    #[cold]
    fn refill_slow(&mut self) {
        while self.cnt <= 56 {
            let b = match self.input.get(self.pos) {
                Some(&b) => b,
                None => {
                    self.overrun += 1;
                    0
                }
            };
            self.buf |= (b as u64) << self.cnt;
            self.pos += 1;
            self.cnt += 8;
        }
    }

    #[inline(always)]
    fn take(&mut self, n: u32) -> u32 {
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.cnt -= n;
        v
    }

    #[inline(always)]
    fn decode(&mut self, table: &[u32], root: u32) -> u32 {
        let mut e = table[(self.buf & ((1 << root) - 1)) as usize];
        if (e >> 4) & 15 == K_SUB {
            self.buf >>= root;
            self.cnt -= root;
            let sub_bits = (e >> 8) & 0xff;
            e = table[(e >> 16) as usize + (self.buf & ((1 << sub_bits) - 1)) as usize];
        }
        let n = e & 15;
        self.buf >>= n;
        self.cnt -= n;
        e
    }
}

/// Reusable decoder state (holds the dynamic Huffman tables).
pub struct Inflater {
    litlen: Vec<u32>,
    dist: Vec<u32>,
    codelen: Vec<u32>,
}

/// Output buffer written through a raw pointer, always keeping `SLACK` spare
/// bytes of capacity so copies can overshoot.
struct Out {
    buf: Vec<u8>,
    len: usize,
}

const SLACK: usize = 32;

impl Out {
    #[inline(always)]
    fn ensure(&mut self, n: usize) {
        if self.len + n + SLACK > self.buf.capacity() {
            self.grow(n);
        }
    }

    #[cold]
    fn grow(&mut self, n: usize) {
        // SAFETY: bytes below `len` are initialised.
        unsafe { self.buf.set_len(self.len) };
        let want = (self.len + n + SLACK).max(self.buf.capacity() * 2);
        self.buf.reserve(want - self.len);
    }
}

impl Default for Inflater {
    fn default() -> Self {
        Self {
            litlen: Vec::with_capacity(2048),
            dist: Vec::with_capacity(1024),
            codelen: Vec::with_capacity(128),
        }
    }
}

impl Inflater {
    /// Inflates a zlib stream. `size_hint` is the expected output size (exact
    /// for git pack entries). At most `limit` bytes are produced; decoding stops
    /// early once the limit is reached.
    pub fn zlib(
        &mut self,
        input: &[u8],
        size_hint: usize,
        limit: usize,
    ) -> Result<Vec<u8>, InflateError> {
        if input.len() < 2
            || input[0] & 0x0f != 8
            || !u16::from_be_bytes([input[0], input[1]]).is_multiple_of(31)
            || input[1] & 0x20 != 0
        {
            return Err(InflateError);
        }
        self.deflate(&input[2..], size_hint, limit)
    }

    pub fn deflate(
        &mut self,
        input: &[u8],
        size_hint: usize,
        limit: usize,
    ) -> Result<Vec<u8>, InflateError> {
        let mut out = Out {
            buf: Vec::with_capacity(size_hint.min(limit) + SLACK),
            len: 0,
        };
        let mut bits = Bits {
            input,
            pos: 0,
            buf: 0,
            cnt: 0,
            overrun: 0,
        };
        loop {
            bits.refill();
            let last = bits.take(1);
            let kind = bits.take(2);
            match kind {
                0 => {
                    // Stored block: realign to a byte boundary and rewind the
                    // bytes still sitting in the bit buffer.
                    let drop = bits.cnt & 7;
                    bits.take(drop);
                    let back = (bits.cnt / 8) as usize;
                    if back > bits.pos {
                        return Err(InflateError);
                    }
                    bits.pos -= back;
                    bits.buf = 0;
                    bits.cnt = 0;
                    if bits.overrun > back {
                        return Err(InflateError);
                    }
                    bits.overrun = 0;
                    let p = bits.pos;
                    let hdr = input.get(p..p + 4).ok_or(InflateError)?;
                    let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                    let nlen = u16::from_le_bytes([hdr[2], hdr[3]]) as usize;
                    if len != !nlen & 0xffff {
                        return Err(InflateError);
                    }
                    let data = input.get(p + 4..p + 4 + len).ok_or(InflateError)?;
                    out.ensure(len);
                    // SAFETY: capacity ensured above.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            data.as_ptr(),
                            out.buf.as_mut_ptr().add(out.len),
                            len,
                        );
                    }
                    out.len += len;
                    bits.pos = p + 4 + len;
                }
                1 => {
                    let f = fixed();
                    decode_block(&mut bits, &mut out, &f.litlen, &f.dist, limit)?;
                }
                2 => {
                    self.read_dynamic(&mut bits)?;
                    decode_block(&mut bits, &mut out, &self.litlen, &self.dist, limit)?;
                }
                _ => return Err(InflateError),
            }
            if bits.overrun > 8 {
                return Err(InflateError);
            }
            if last == 1 || out.len >= limit {
                break;
            }
        }
        let mut buf = out.buf;
        // SAFETY: every byte below `out.len` has been written.
        unsafe { buf.set_len(out.len.min(limit)) };
        Ok(buf)
    }

    fn read_dynamic(&mut self, bits: &mut Bits) -> Result<(), InflateError> {
        bits.refill();
        let hlit = bits.take(5) as usize + 257;
        let hdist = bits.take(5) as usize + 1;
        let hclen = bits.take(4) as usize + 4;
        if hlit > 286 || hdist > 30 {
            return Err(InflateError);
        }
        let mut cl_lens = [0u8; 19];
        for &i in &CODELEN_ORDER[..hclen] {
            bits.refill();
            cl_lens[i] = bits.take(3) as u8;
        }
        build(&mut self.codelen, &cl_lens, CODELEN_BITS, sym_entry)?;

        let mut lens = [0u8; 320];
        let total = hlit + hdist;
        let mut i = 0;
        while i < total {
            bits.refill();
            let e = bits.decode(&self.codelen, CODELEN_BITS);
            if (e >> 4) & 15 != K_SYM {
                return Err(InflateError);
            }
            let sym = e >> 16;
            let (val, rep) = match sym {
                0..=15 => (sym as u8, 1),
                16 => {
                    if i == 0 {
                        return Err(InflateError);
                    }
                    (lens[i - 1], 3 + bits.take(2) as usize)
                }
                17 => (0, 3 + bits.take(3) as usize),
                18 => (0, 11 + bits.take(7) as usize),
                _ => return Err(InflateError),
            };
            if i + rep > total {
                return Err(InflateError);
            }
            lens[i..i + rep].fill(val);
            i += rep;
        }
        if lens[256] == 0 {
            return Err(InflateError);
        }
        build(&mut self.litlen, &lens[..hlit], LITLEN_BITS, litlen_entry)?;
        build(&mut self.dist, &lens[hlit..total], DIST_BITS, dist_entry)?;
        Ok(())
    }
}

#[inline(always)]
fn decode_block(
    bits: &mut Bits,
    out: &mut Out,
    litlen: &[u32],
    dist: &[u32],
    limit: usize,
) -> Result<(), InflateError> {
    loop {
        if out.len >= limit {
            return Ok(());
        }
        out.ensure(258);
        bits.refill();
        let e = bits.decode(litlen, LITLEN_BITS);
        let kind = (e >> 4) & 15;
        if kind == K_LIT {
            // SAFETY: capacity ensured above.
            unsafe { *out.buf.as_mut_ptr().add(out.len) = (e >> 16) as u8 };
            out.len += 1;
            // A second literal fits in the remaining bits without a refill.
            if bits.cnt >= 15 {
                let e2 = litlen[(bits.buf & ((1 << LITLEN_BITS) - 1)) as usize];
                if (e2 >> 4) & 15 == K_LIT {
                    let n = e2 & 15;
                    bits.buf >>= n;
                    bits.cnt -= n;
                    unsafe { *out.buf.as_mut_ptr().add(out.len) = (e2 >> 16) as u8 };
                    out.len += 1;
                }
            }
            continue;
        }
        if kind == K_END {
            return Ok(());
        }
        if kind != K_LEN {
            return Err(InflateError);
        }
        let len = (e >> 16) as usize + bits.take((e >> 8) & 0xff) as usize;
        let d = bits.decode(dist, DIST_BITS);
        if (d >> 4) & 15 != K_DIST {
            return Err(InflateError);
        }
        let distance = (d >> 16) as usize + bits.take((d >> 8) & 0xff) as usize;
        if distance > out.len {
            return Err(InflateError);
        }
        // SAFETY: capacity for len + SLACK ensured; source lies within written data.
        unsafe {
            let base = out.buf.as_mut_ptr();
            let dst = base.add(out.len);
            let src = dst.sub(distance);
            if distance >= 8 {
                let mut i = 0;
                while i < len {
                    std::ptr::write_unaligned(
                        dst.add(i) as *mut u64,
                        std::ptr::read_unaligned(src.add(i) as *const u64),
                    );
                    i += 8;
                }
            } else if distance == 1 {
                std::ptr::write_bytes(dst, *src, len);
            } else {
                for i in 0..len {
                    *dst.add(i) = *src.add(i);
                }
            }
        }
        out.len += len;
    }
}

//! Dense storage of the HDF5 1.8 format (many links in a group, many or large attributes): the objects lie in a fractal
//! heap, a version-2 B-tree lists their heap ids.
use crate::{Cur, H5, UNDEF};
use anyhow::{bail, Result};

/// What of a fractal heap's header is needed to find an object.
struct Heap {
    id_len: usize,
    /// bytes of an offset / of a length in a heap id
    off_len: usize,
    len_len: usize,
    width: u64,
    start: u64,
    /// rows of the doubling table that hold direct blocks
    direct_rows: u32,
    root: u64,
    /// rows of the root indirect block; 0: the root is a direct block
    rows: u64,
    /// B-tree of the huge objects, stored outside the heap
    huge: u64,
}

/// bytes to store any value up to `max`
fn enc(max: u64) -> usize {
    max.max(1).ilog2() as usize / 8 + 1
}

impl H5 {
    /// All objects of a dense storage; a B-tree record holds the heap id at byte `id_at`.
    pub(crate) fn dense(&self, heap: u64, index: u64, id_at: usize) -> Result<Vec<Vec<u8>>> {
        let h = self.fractal_heap(heap)?;
        self.btree2(index)?.iter().map(|r| self.heap_object(&h, Cur::new(r), id_at)).collect()
    }

    fn fractal_heap(&self, addr: u64) -> Result<Heap> {
        let (so, sl) = (self.so, self.sl);
        let b = self.read_at(addr, 22 + 12 * sl + 3 * so)?;
        if &b[..4] != b"FRHP" {
            bail!("{}: no fractal heap at {addr}", self.path.display());
        }
        let mut c = Cur::new(&b);
        c.skip(5)?;
        let id_len = c.uint(2)? as usize;
        if c.uint(2)? != 0 {
            bail!("{}: filtered fractal heaps are not supported", self.path.display());
        }
        c.skip(1)?;
        let max_obj = c.uint(4)?;
        c.skip(sl)?;
        let huge = c.uint(so)?;
        c.skip(9 * sl + so)?;
        let width = c.uint(2)?;
        let start = c.uint(sl)?;
        let max_direct = c.uint(sl)?;
        let bits = c.uint(2)? as usize;
        c.skip(2)?;
        let root = c.uint(so)?;
        let rows = c.uint(2)?;
        if width == 0 || start == 0 || max_direct < start {
            bail!("{}: broken fractal heap at {addr}", self.path.display());
        }
        Ok(Heap { id_len, off_len: bits.div_ceil(8), len_len: enc(max_direct).min(enc(max_obj)), width, start, direct_rows: max_direct.ilog2() - start.ilog2() + 2, root, rows, huge })
    }

    fn heap_object(&self, h: &Heap, mut rec: Cur, id_at: usize) -> Result<Vec<u8>> {
        rec.skip(id_at)?;
        let mut id = Cur::new(rec.take(h.id_len)?);
        let head = id.u8()?;
        match head >> 4 & 3 {
            0 => {}
            2 => return Ok(id.take((head & 15) as usize + 1)?.to_vec()),
            // the id is a key of the B-tree (address, length, key), or holds address and length itself where they fit
            1 if h.id_len > self.so + self.sl => {
                let (a, n) = (id.uint(self.so)?, id.uint(self.sl)?);
                return self.read_at(a, n as usize);
            }
            1 => {
                let key = id.uint(self.sl.min(h.id_len - 1))?;
                for r in self.btree2(h.huge)? {
                    let mut c = Cur::new(&r);
                    let (a, n) = (c.uint(self.so)?, c.uint(self.sl)?);
                    if c.uint(self.sl)? == key {
                        return self.read_at(a, n as usize);
                    }
                }
                bail!("{}: no huge object {key} in a fractal heap", self.path.display());
            }
            k => bail!("{}: fractal heap object of kind {k}", self.path.display()),
        }
        let mut off = id.uint(h.off_len)?;
        let len = id.uint(h.len_len)? as usize;
        let mut block = h.root;
        let mut direct = h.rows == 0;
        // down the doubling table: rows 0 and 1 have blocks of `start` bytes, every later row twice the one before
        while !direct {
            let row0 = h.width * h.start;
            let (row, size, before) = if off < row0 {
                (0, h.start, 0)
            } else {
                let k = (off / row0).ilog2();
                (k + 1, h.start << k, row0 << k)
            };
            let col = (off - before) / size;
            off = (off - before) % size;
            let entry = 5 + self.so + h.off_len + (row as u64 * h.width + col) as usize * self.so;
            block = Cur::new(&self.read_at(block + entry as u64, self.so)?).uint(self.so)?;
            if block == UNDEF {
                bail!("{}: a fractal heap id points nowhere", self.path.display());
            }
            direct = row < h.direct_rows;
        }
        self.read_at(block + off, len)
    }

    /// The records of a version-2 B-tree.
    fn btree2(&self, addr: u64) -> Result<Vec<Vec<u8>>> {
        let b = self.read_at(addr, 18 + self.so)?;
        if &b[..4] != b"BTHD" {
            bail!("{}: no version-2 B-tree at {addr}", self.path.display());
        }
        let mut c = Cur::new(&b);
        c.skip(6)?;
        let node = c.uint(4)? as usize;
        let rec = c.uint(2)? as usize;
        let depth = c.uint(2)? as usize;
        c.skip(2)?;
        let root = c.uint(self.so)?;
        let n = c.uint(2)? as usize;
        if rec == 0 || node < 10 + rec {
            bail!("{}: broken version-2 B-tree at {addr}", self.path.display());
        }
        // per depth: bytes of a node's total record count (none for leaves), from the most records a node can hold
        let leaf = ((node - 10) / rec) as u64;
        let count = enc(leaf);
        let (mut total, mut widths) = (leaf, vec![0usize]);
        for d in 1..=depth {
            let ptr = self.so + count + widths[d - 1];
            let most = (node.saturating_sub(10 + ptr) / (rec + ptr)) as u64;
            total = (most + 1).saturating_mul(total).saturating_add(most);
            widths.push(enc(total));
        }
        let mut out = Vec::new();
        let mut todo = if root == UNDEF { vec![] } else { vec![(root, n, depth)] };
        while let Some((a, n, d)) = todo.pop() {
            let b = self.read_at(a, node)?;
            if &b[..4] != if d == 0 { b"BTLF" } else { b"BTIN" } {
                bail!("{}: no version-2 B-tree node at {a}", self.path.display());
            }
            let mut c = Cur::new(&b);
            c.skip(6)?;
            for _ in 0..n {
                out.push(c.take(rec)?.to_vec());
            }
            if d > 0 {
                for _ in 0..=n {
                    let child = c.uint(self.so)?;
                    let k = c.uint(count)? as usize;
                    c.skip(widths[d - 1])?;
                    todo.push((child, k, d - 1));
                }
            }
        }
        Ok(out)
    }
}

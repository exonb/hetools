//! What is known of files and disks, in the many layouts of MS-FSCC.
use crate::wire::{name_out, time_out, utf16, Put};
use crate::Meta;

/// the smallest piece of a disk, as far as anybody is told
const UNIT: u64 = 4096;

pub fn attributes(m: &Meta) -> u32 {
    (if m.dir { 0x10 } else { 0x80 }) | m.read_only as u32
}

/// The number of a file: of its path, so that it is the same wherever it is asked for.
pub fn number(path: &str) -> u64 {
    path.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3)) | 1
}

fn held(m: &Meta) -> u64 {
    m.size.next_multiple_of(UNIT)
}

/// created, read, written, changed: only one is known
pub fn times(o: &mut Vec<u8>, m: &Meta) {
    (0..4).for_each(|_| { o.p64(time_out(m.modified)); });
}

/// Information of `class` on a file. None: there is no such.
pub fn file(class: u8, m: &Meta, path: &str, leaving: bool) -> Option<Vec<u8>> {
    let mut o = Vec::new();
    match class {
        4 => {
            times(&mut o, m);
            o.p32(attributes(m)).p32(0);
        }
        5 => {
            o.p64(held(m)).p64(m.size).p32(1).extend([leaving as u8, m.dir as u8, 0, 0]);
        }
        6 => { o.p64(number(path)); }
        // extended attributes, mode, alignment: none
        7 | 16 | 17 => { o.p32(0); }
        8 => { o.p32(0x1f_01ff); }
        14 => { o.p64(0); }
        18 => {
            for c in [4, 5, 6, 7, 8, 14, 16, 17] {
                o.extend(file(c, m, path, leaving)?);
            }
            let name = [utf16("\\"), name_out(path).chunks_exact(2).flat_map(|c| if c == [b'/', 0] { [b'\\', 0] } else { [c[0], c[1]] }).collect()].concat();
            o.p32(name.len() as u32).extend(name);
        }
        22 if m.dir => {}
        22 => {
            let name = utf16("::$DATA");
            o.p32(0).p32(name.len() as u32).p64(m.size).p64(held(m)).extend(name);
        }
        34 => {
            times(&mut o, m);
            o.p64(held(m)).p64(m.size).p32(attributes(m)).p32(0);
        }
        35 => { o.p32(attributes(m)).p32(0); }
        _ => return None,
    }
    Some(o)
}

/// Information of `class` on the disk.
pub fn disk(class: u8, name: &str, (all, free): (u64, u64)) -> Option<Vec<u8>> {
    let mut o = Vec::new();
    match class {
        1 => {
            let label = utf16(name);
            o.p64(0).p32(number(name) as u32).p32(label.len() as u32).extend([0, 0]);
            o.extend(label);
        }
        3 => { o.p64(all / UNIT).p64(free / UNIT).p32(8).p32(512); }
        // a disk, far away
        4 => { o.p32(7).p32(0x10); }
        5 => {
            let fs = utf16("NTFS");
            // case is kept, Unicode
            o.p32(6).p32(255).p32(fs.len() as u32).extend(fs);
        }
        7 => { o.p64(all / UNIT).p64(free / UNIT).p64(free / UNIT).p32(8).p32(512); }
        11 => { o.p32(512).p32(4096).p32(4096).p32(4096).p32(3).p32(0).p32(0); }
        _ => return None,
    }
    Some(o)
}

/// Everything for everyone: who may do what, the files themselves decide.
pub fn security() -> Vec<u8> {
    let world = [1u8, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    let mut o = vec![1, 0];
    // self-relative, with a list: owner at 20, group at 32, list at 44
    o.p16(0x8004).p32(20).p32(32).p32(0).p32(44);
    o.extend(world);
    o.extend(world);
    o.extend([2, 0, 28, 0, 1, 0, 0, 0, 0, 3, 20, 0]);
    o.p32(0x1f_01ff).extend(world);
    o
}

/// One entry of a listing in the layout `class`, without the offset to the next one. `path`: of the entry.
pub fn entry(class: u8, name: &str, path: &str, m: &Meta) -> Option<Vec<u8>> {
    let n = name_out(name);
    let mut o = Vec::with_capacity(104 + n.len());
    o.p32(0).p32(0);
    if class != 12 {
        times(&mut o, m);
        o.p64(m.size).p64(held(m)).p32(attributes(m));
    }
    o.p32(n.len() as u32);
    match class {
        1 | 12 => {}
        2 => { o.p32(0); }
        3 => o.resize(94, 0),
        37 => {
            o.resize(96, 0);
            o.p64(number(path));
        }
        38 => { o.p32(0).p32(0).p64(number(path)); }
        _ => return None,
    }
    o.extend(n);
    Some(o)
}

//! Lengths of the codes that zstd and bzip2 write.

/// Lengths of a Huffman code of at most `max` bits for the counts `c` (two of them or more above 0).
pub(crate) fn lengths<const N: usize>(c: &[u32; N], max: u32) -> [u8; N] {
    let mut order: Vec<(u32, u32)> = c.iter().enumerate().filter(|x| *x.1 > 0).map(|(s, &c)| (c, s as u32)).collect();
    order.sort_unstable();
    let n = order.len();
    // two queues, the symbols and the pairs made of them, both in the order of their counts; `up` is the pair a node went into
    let mut sum: Vec<u64> = order.iter().map(|x| x.0 as u64).collect();
    let mut up = vec![0usize; 2 * n - 1];
    let (mut a, mut b) = (0, n);
    for k in n..2 * n - 1 {
        let mut s = 0;
        for _ in 0..2 {
            let i = if a < n && (b >= k || sum[a] <= sum[b]) { &mut a } else { &mut b };
            s += sum[*i];
            up[*i] = k;
            *i += 1;
        }
        sum.push(s);
    }
    let mut depth = vec![0u32; 2 * n - 1];
    for k in (0..2 * n - 2).rev() {
        depth[k] = depth[up[k]] + 1;
    }
    // too long codes are cut, which takes more than there is of the code space (in units of the longest code); it is given back by
    // making the rarest codes longer that still can be, then what is left over goes to the most frequent ones that fit
    let mut len: Vec<u32> = depth[..n].iter().map(|&d| d.min(max)).collect();
    let mut used: i64 = len.iter().map(|&l| 1i64 << (max - l)).sum();
    let full = 1i64 << max;
    while used > full {
        let i = len.iter().position(|&l| l < max).unwrap();
        len[i] += 1;
        used -= 1 << (max - len[i]);
    }
    for l in len.iter_mut().rev() {
        while used < full && *l > 1 && used + (1 << (max - *l)) <= full {
            used += 1 << (max - *l);
            *l -= 1;
        }
    }
    let mut out = [0; N];
    order.iter().zip(&len).for_each(|(x, &l)| out[x.1 as usize] = l as u8);
    out
}

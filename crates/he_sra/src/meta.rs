//! Metadata (`md/cur`): a tree of named nodes with attributes and a value. Version 1: flat `name\0value` nodes;
//! version 2: `u8 bits` (name length, has attributes, has children), name, attribute tree, child tree, value.
use crate::kar::{pbst, NATIVE};
use anyhow::{ensure, Result};

#[derive(Debug, Default)]
pub(crate) struct Node {
    pub name: String,
    pub attrs: Vec<(String, Vec<u8>)>,
    pub value: Vec<u8>,
    pub kids: Vec<Node>,
}

fn split0(b: &[u8]) -> (String, Vec<u8>) {
    let i = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    (String::from_utf8_lossy(&b[..i]).into_owned(), b.get(i + 1..).unwrap_or(&[]).to_vec())
}

fn node_v2(b: &[u8]) -> Result<Node> {
    ensure!(!b.is_empty(), "metadata node empty");
    let bits = b[0];
    let nl = (bits >> 2) as usize + 1;
    ensure!(b.len() > nl, "metadata node truncated");
    let mut n = Node { name: String::from_utf8_lossy(&b[1..1 + nl]).into_owned(), ..Default::default() };
    let mut rest = &b[1 + nl..];
    if bits & 1 != 0 {
        let (a, sz) = pbst(rest)?;
        n.attrs = a.into_iter().map(split0).collect();
        rest = &rest[sz..];
    }
    if bits & 2 != 0 {
        let (k, sz) = pbst(rest)?;
        n.kids = k.into_iter().map(node_v2).collect::<Result<_>>()?;
        rest = &rest[sz..];
    }
    n.value = rest.to_vec();
    Ok(n)
}

/// the top-level nodes of a metadata file
pub(crate) fn parse(b: &[u8]) -> Result<Vec<Node>> {
    ensure!(b.len() >= 8, "metadata truncated");
    ensure!(u32::from_le_bytes(b[..4].try_into().unwrap()) == NATIVE, "metadata byte order");
    let ver = u32::from_le_bytes(b[4..8].try_into().unwrap());
    let nodes = pbst(&b[8..])?.0;
    if ver == 1 {
        return Ok(nodes
            .into_iter()
            .map(|x| {
                let (name, value) = split0(x);
                Node { name, value, ..Default::default() }
            })
            .collect());
    }
    nodes.into_iter().map(node_v2).collect()
}

/// the node at a `/`-separated path
pub(crate) fn find<'a>(nodes: &'a [Node], path: &str) -> Option<&'a Node> {
    let (head, rest) = path.split_once('/').map_or((path, None), |(a, b)| (a, Some(b)));
    let n = nodes.iter().find(|n| n.name == head)?;
    match rest {
        None => Some(n),
        Some(r) => find(&n.kids, r),
    }
}

impl Node {
    pub(crate) fn attr(&self, k: &str) -> Option<&[u8]> {
        self.attrs.iter().find(|a| a.0 == k).map(|a| &a.1[..])
    }
}

//! Subscriptions: prefixes, each as often as it was asked for.
use std::collections::BTreeMap;
use std::ops::Bound::{Included, Unbounded};

#[derive(Default)]
pub(crate) struct Subs {
    map: BTreeMap<Vec<u8>, u32>,
    bytes: usize,
}

impl Subs {
    /// Whether it is new.
    pub fn add(&mut self, p: &[u8]) -> bool {
        if let Some(n) = self.map.get_mut(p) {
            *n = n.saturating_add(1);
            return false;
        }
        self.bytes += crate::types::weight(p.len());
        self.map.insert(p.to_vec(), 1).is_none()
    }

    /// None: it was not there. Whether it was the last of its kind.
    pub fn remove(&mut self, p: &[u8]) -> Option<bool> {
        let n = self.map.get_mut(p)?;
        *n -= 1;
        let last = *n == 0;
        if last {
            self.map.remove(p);
            self.bytes -= crate::types::weight(p.len());
        }
        Some(last)
    }

    pub fn has(&self, p: &[u8]) -> bool {
        self.map.contains_key(p)
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        self.map.keys().map(|k| &k[..])
    }

    /// Whether one of them begins `topic`.
    pub fn matches(&self, topic: &[u8]) -> bool {
        // a prefix of `t` that is there sorts before `t`, and every key between the two starts with it: so it also begins what the
        // last key before `t` has in common with `t`
        let mut t = topic;
        loop {
            let Some((k, _)) = self.map.range::<[u8], _>((Unbounded, Included(t))).next_back() else { return false };
            let same = k.iter().zip(t).take_while(|(a, b)| a == b).count();
            if same == k.len() {
                return true;
            }
            t = &t[..same];
        }
    }
}

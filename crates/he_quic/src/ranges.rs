//! Sets of numbers as ranges, ascending, neither overlapping nor touching.
use std::collections::VecDeque;
use std::ops::Range;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ranges(VecDeque<Range<u64>>);

impl Ranges {
    /// The ranges that `r` overlaps, or with `touching` also those it touches: first, end.
    fn hit(&self, r: &Range<u64>, touching: bool) -> (usize, usize) {
        let gap = !touching as u64;
        let i = self.0.partition_point(|x| x.end < r.start + gap);
        (i, i + self.0.range(i..).take_while(|x| x.start + gap <= r.end).count())
    }

    pub fn insert(&mut self, r: Range<u64>) {
        if r.is_empty() {
            return;
        }
        let (i, j) = self.hit(&r, true);
        if i == j {
            return self.0.insert(i, r);
        }
        self.0[i] = self.0[i].start.min(r.start)..self.0[j - 1].end.max(r.end);
        if j > i + 1 {
            self.0.drain(i + 1..j);
        }
    }

    pub fn remove(&mut self, r: Range<u64>) {
        if r.is_empty() {
            return;
        }
        let (i, j) = self.hit(&r, false);
        if i == j {
            return;
        }
        let (start, end) = (self.0[i].start, self.0[j - 1].end);
        self.0.drain(i..j);
        if end > r.end {
            self.0.insert(i, r.end..end);
        }
        if start < r.start {
            self.0.insert(i, start..r.start);
        }
    }

    pub fn contains(&self, v: u64) -> bool {
        self.0.get(self.0.partition_point(|x| x.end <= v)).is_some_and(|x| x.start <= v)
    }

    /// What `r` has in common with the set.
    pub fn within(&self, r: Range<u64>) -> impl Iterator<Item = Range<u64>> + '_ {
        let (i, j) = if r.is_empty() { (0, 0) } else { self.hit(&r, false) };
        self.0.range(i..j).map(move |x| x.start.max(r.start)..x.end.min(r.end))
    }

    pub fn first(&self) -> Option<&Range<u64>> {
        self.0.front()
    }

    pub fn last(&self) -> Option<&Range<u64>> {
        self.0.back()
    }

    pub fn pop_first(&mut self) -> Option<Range<u64>> {
        self.0.pop_front()
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Range<u64>> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

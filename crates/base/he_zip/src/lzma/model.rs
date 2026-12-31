//! What encoder and decoder share: the adaptive bit probabilities, where each kind lies among them, and the states.

/// probability that a bit is 0, of `1 << 11`
pub(super) type Prob = u16;
pub(super) const HALF: Prob = 1 << 10;

pub(super) const STATES: usize = 12;
/// shortest and longest match
pub(super) const MIN: usize = 2;
pub(super) const MAX: usize = 273;

// places among the probabilities
pub(super) const IS_MATCH: usize = 0;
pub(super) const IS_REP: usize = IS_MATCH + (STATES << 4);
pub(super) const IS_REP0: usize = IS_REP + STATES;
pub(super) const IS_REP1: usize = IS_REP0 + STATES;
pub(super) const IS_REP2: usize = IS_REP1 + STATES;
pub(super) const IS_LONG: usize = IS_REP2 + STATES;
/// trees of 6 bits, one for each of 4 classes of lengths
pub(super) const SLOT: usize = IS_LONG + (STATES << 4);
/// reverse trees of the low bits of distances: a block of 32 for each of the slots 4 to 13
pub(super) const LOW: usize = SLOT + (4 << 6);
pub(super) const ALIGN: usize = LOW + (10 << 5);
/// lengths of matches, then of repeated ones: 2 choices, 16 trees of 3 bits, 16 more, one of 8 bits
pub(super) const LEN: usize = ALIGN + 16;
pub(super) const REP_LEN: usize = LEN + LEN_SIZE;
pub(super) const LEN_SIZE: usize = 2 + (16 << 3) * 2 + 256;
/// 0x300 for each literal context
pub(super) const LIT: usize = REP_LEN + LEN_SIZE;

// the states: 0 to 6 after a literal, 7 to 11 after a match
pub(super) const AFTER_LIT: [u8; STATES] = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 4, 5];
#[inline(always)]
pub(super) fn after_match(s: usize) -> usize {
    if s < 7 { 7 } else { 10 }
}
#[inline(always)]
pub(super) fn after_rep(s: usize) -> usize {
    if s < 7 { 8 } else { 11 }
}
#[inline(always)]
pub(super) fn after_short(s: usize) -> usize {
    if s < 7 { 9 } else { 11 }
}

/// The parameters of a stream: high bits of the byte before (`lc`) and low bits of the position (`lp`) that choose the
/// probabilities of a literal, low bits of the position (`pb`) that choose the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Props {
    pub lc: u8,
    pub lp: u8,
    pub pb: u8,
}

impl Default for Props {
    fn default() -> Props {
        Props { lc: 3, lp: 0, pb: 2 }
    }
}

impl Props {
    /// From the byte that LZMA streams and containers hold.
    pub fn from_byte(b: u8) -> Option<Props> {
        (b < 225).then_some(Props { lc: b % 9, lp: b / 9 % 5, pb: b / 45 })
    }
    pub fn byte(self) -> u8 {
        (self.pb * 5 + self.lp) * 9 + self.lc
    }
    pub(super) fn probs(self) -> usize {
        LIT + (0x300 << (self.lc + self.lp))
    }
}

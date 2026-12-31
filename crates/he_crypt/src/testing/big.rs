//! Whole numbers of any size as school teaches them: slow, and nothing in common with the code under test.
use std::cmp::Ordering;

/// Digits of 32 bits, lowest first, the highest is not 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Big(Vec<u32>);

impl PartialOrd for Big {
    fn partial_cmp(&self, b: &Big) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}

impl Ord for Big {
    fn cmp(&self, b: &Big) -> Ordering {
        self.0.len().cmp(&b.0.len()).then_with(|| self.0.iter().rev().cmp(b.0.iter().rev()))
    }
}

impl From<u128> for Big {
    fn from(x: u128) -> Big {
        Big::of(&x.to_le_bytes())
    }
}

impl Big {
    fn trimmed(mut d: Vec<u32>) -> Big {
        while d.last() == Some(&0) {
            d.pop();
        }
        Big(d)
    }

    /// Lowest byte first.
    pub fn of(b: &[u8]) -> Big {
        Big::trimmed(b.chunks(4).map(|c| c.iter().rev().fold(0, |x, b| x << 8 | *b as u32)).collect())
    }

    pub fn bytes<const N: usize>(&self) -> [u8; N] {
        let mut b: Vec<u8> = self.0.iter().flat_map(|d| d.to_le_bytes()).collect();
        assert!(b.iter().skip(N).all(|x| *x == 0), "does not fit");
        b.resize(N, 0);
        b.try_into().unwrap()
    }

    pub fn two_to(n: usize) -> Big {
        let mut d = vec![0; n / 32 + 1];
        d[n / 32] = 1 << (n % 32);
        Big(d)
    }

    pub fn bit(&self, n: usize) -> bool {
        self.0.get(n / 32).is_some_and(|d| d >> (n % 32) & 1 == 1)
    }

    pub fn add(&self, b: &Big) -> Big {
        let mut carry = 0;
        let mut d = Vec::new();
        for i in 0..self.0.len().max(b.0.len()) + 1 {
            let digit = |x: &Big| x.0.get(i).copied().unwrap_or(0) as u64;
            let s = digit(self) + digit(b) + carry;
            d.push(s as u32);
            carry = s >> 32;
        }
        Big::trimmed(d)
    }

    /// `b` is not larger.
    pub fn sub(&self, b: &Big) -> Big {
        assert!(*self >= *b);
        let mut borrow = 0;
        let mut d = Vec::new();
        for (i, x) in self.0.iter().enumerate() {
            let s = *x as i64 - b.0.get(i).copied().unwrap_or(0) as i64 - borrow;
            borrow = (s < 0) as i64;
            d.push((s + (borrow << 32)) as u32);
        }
        Big::trimmed(d)
    }

    pub fn mul(&self, b: &Big) -> Big {
        let mut d = vec![0u32; self.0.len() + b.0.len()];
        for (i, x) in self.0.iter().enumerate() {
            let mut carry = 0;
            for (j, y) in b.0.iter().enumerate() {
                let s = *x as u64 * *y as u64 + d[i + j] as u64 + carry;
                d[i + j] = s as u32;
                carry = s >> 32;
            }
            d[i + b.0.len()] = carry as u32;
        }
        Big::trimmed(d)
    }

    /// Long division, one bit at a time.
    pub fn rem(&self, m: &Big) -> Big {
        let mut r = Big(Vec::new());
        for i in (0..32 * self.0.len()).rev() {
            let mut carry = self.bit(i) as u32;
            for d in &mut r.0 {
                (*d, carry) = (*d << 1 | carry, *d >> 31);
            }
            if carry != 0 {
                r.0.push(carry);
            }
            if r >= *m {
                r = r.sub(m);
            }
        }
        r
    }
}

/// The arithmetic the others are measured by, against numbers of 128 bits.
#[test]
fn big_numbers() {
    let mut rng = super::Rng(1);
    for _ in 0..2000 {
        let (a, b) = (rng.wide() >> rng.below(128), rng.wide() >> rng.below(128));
        let (x, y) = (Big::from(a), Big::from(b));
        assert_eq!(a.cmp(&b), x.cmp(&y));
        assert_eq!(Big::from(a.max(b) - a.min(b)), x.clone().max(y.clone()).sub(&x.clone().min(y.clone())));
        assert_eq!(Big::from((a >> 1) + (b >> 1)), Big::from(a >> 1).add(&Big::from(b >> 1)));
        assert_eq!(Big::from((a >> 64) * (b >> 64)), Big::from(a >> 64).mul(&Big::from(b >> 64)));
        if b != 0 {
            assert_eq!(Big::from(a % b), x.rem(&y));
            // (q b + r) mod b, with a product of up to 256 bits
            assert_eq!(Big::from(a % b), x.mul(&y).add(&Big::from(a % b)).rem(&y));
        }
        assert_eq!(x.add(&y).sub(&y), x);
        assert_eq!(x.add(&y).mul(&x), x.mul(&x).add(&y.mul(&x)));
    }
}

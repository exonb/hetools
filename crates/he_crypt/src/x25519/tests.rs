use super::*;
use crate::testing::{hexn, Big, Rng};

fn p() -> Big {
    Big::two_to(255).sub(&Big::from(19))
}

fn nine() -> [u8; 32] {
    Big::from(9).bytes()
}

/// The number the limbs stand for, mod p.
fn number(x: Fe) -> Big {
    x.0.iter().enumerate().fold(Big::from(0), |s, (i, l)| s.add(&Big::from(*l as u128).mul(&Big::two_to(51 * i)))).rem(&p())
}

/// The largest limb of a product.
const PRODUCT: u64 = (1 << 51) + (1 << 13) - 1;
/// The largest limb a product takes.
const TAKES: u64 = (1 << 54) - 1;

fn product(x: Fe) -> Fe {
    assert!(x.0.iter().all(|l| *l <= PRODUCT), "{:x?}", x.0);
    x
}

/// All limbs at each edge, then edges and random limbs mixed, none above `most`.
fn samples(most: u64, n: usize, rng: &mut Rng) -> Vec<Fe> {
    let edges = [0, 1, 18, 19, 20, M - 19, M - 18, M - 1, M, M + 1, PRODUCT - 1, PRODUCT, 2 * M, 1 << 52, 1 << 53, TAKES - 1, TAKES];
    let edges: Vec<u64> = edges.into_iter().filter(|x| *x <= most).collect();
    let mut one = |i: usize| match edges.get(i) {
        Some(x) => Fe([*x; 5]),
        None => Fe(std::array::from_fn(|_| if rng.below(2) == 0 { edges[rng.below(edges.len())] } else { rng.next() % (most + 1) })),
    };
    let mut o: Vec<Fe> = (0..n).map(&mut one).collect();
    // p - 1, p, p + 1, 2^255 - 1
    o.extend([M - 19, M - 18, M - 17, M].map(|l| Fe([l, M, M, M, M])));
    o
}

/// Products, sums and the way to bytes against long arithmetic, up to the limbs the comments allow.
#[test]
fn field() {
    let mut rng = Rng(2);
    let (a, b) = (samples(TAKES, 1500, &mut rng), samples(TAKES, 1500, &mut rng));
    for (i, a) in a.iter().enumerate() {
        let x = number(*a);
        assert_eq!(number(product(a.square())), x.mul(&x).rem(&p()), "square {:x?}", a.0);
        assert_eq!(a.bytes(), x.bytes(), "bytes {:x?}", a.0);
        for b in [b[i], b[rng.below(b.len())], b[0], *a] {
            assert_eq!(number(product(a.mul(b))), x.mul(&number(b)).rem(&p()), "{:x?} * {:x?}", a.0, b.0);
        }
    }
    // TAKES is larger than the sum or difference of any two products
    assert!(PRODUCT + 2 * M <= TAKES);
    let (a, b) = (samples(PRODUCT, 700, &mut rng), samples(PRODUCT, 700, &mut rng));
    for a in &a {
        let b = b[rng.below(b.len())];
        let (x, y) = (number(*a), number(b));
        assert_eq!(number(a.add(b)), x.add(&y).rem(&p()));
        assert_eq!(number(a.sub(b)), x.add(&p()).sub(&y).rem(&p()), "{:x?} - {:x?}", a.0, b.0);
    }
    assert_eq!(number(Fe([PRODUCT; 5]).sub(Fe([PRODUCT; 5]))), Big::from(0));
    assert_eq!(number(ZERO.sub(Fe([PRODUCT; 5]))), p().sub(&number(Fe([PRODUCT; 5]))));
}

#[test]
fn inverse() {
    assert_eq!(ZERO.invert().bytes(), [0; 32]);
    for a in samples(PRODUCT, 200, &mut Rng(3)) {
        if number(a) != Big::from(0) {
            assert_eq!(product(a.invert()).mul(a).bytes(), Big::from(1).bytes(), "{:x?}", a.0);
        }
    }
}

#[test]
fn bytes_in_and_out() {
    let mut rng = Rng(4);
    for i in 0..256 + 500 {
        // every single bit, then random ones; the highest is ignored
        let b: [u8; 32] = if i < 256 { Big::two_to(i).bytes() } else { rng.array() };
        let mut low = b;
        low[31] &= 127;
        assert_eq!(Fe::of(&b).bytes(), Big::of(&low).rem(&p()).bytes());
    }
}

#[test]
fn swapping() {
    let (a, b) = (Fe([1, 2, 3, 4, u64::MAX]), Fe([5, 6, 7, 8, 0]));
    for bit in [0, 1] {
        let (mut x, mut y) = (a, b);
        swap(bit, &mut x, &mut y);
        assert_eq!((x.0, y.0), if bit == 0 { (a.0, b.0) } else { (b.0, a.0) });
    }
}

/// X25519 by long arithmetic, and by the plain formulas of the curve (u: the difference, A = 486662) in place of those of the RFC.
fn slow(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let p = p();
    let mul = |a: &Big, b: &Big| a.mul(b).rem(&p);
    let add = |a: &Big, b: &Big| a.add(b).rem(&p);
    let sub = |a: &Big, b: &Big| a.add(&p).sub(b).rem(&p);
    let square = |a: &Big| mul(a, a);
    let mut u = *u;
    u[31] &= 127;
    let u = Big::of(&u).rem(&p);
    let mut k = *scalar;
    k[0] &= 248;
    k[31] = k[31] & 127 | 64;
    let k = Big::of(&k);
    let twice = |(x, z): &(Big, Big)| {
        let (xx, zz, xz) = (square(x), square(z), mul(x, z));
        (square(&sub(&xx, &zz)), mul(&mul(&Big::from(4), &xz), &add(&add(&xx, &mul(&Big::from(486662), &xz)), &zz)))
    };
    let sum = |(x, z): &(Big, Big), (v, w): &(Big, Big)| (square(&sub(&mul(x, v), &mul(z, w))), mul(&u, &square(&sub(&mul(x, w), &mul(z, v)))));
    // (a, b) = (n u, (n + 1) u)
    let (mut a, mut b) = ((Big::from(1), Big::from(0)), (u.clone(), Big::from(1)));
    for i in (0..255).rev() {
        (a, b) = if k.bit(i) { (sum(&a, &b), twice(&b)) } else { (twice(&a), sum(&a, &b)) };
    }
    let power = p.sub(&Big::from(2));
    let inverse = (0..255).rev().fold(Big::from(1), |r, i| if power.bit(i) { mul(&square(&r), &a.1) } else { square(&r) });
    mul(&a.0, &inverse).bytes()
}

#[test]
fn against_slow() {
    let mut rng = Rng(5);
    for _ in 0..25 {
        let (k, u) = (rng.array(), rng.array());
        assert_eq!(x25519(&k, &u), slow(&k, &u));
    }
    let edges = [[0; 32], [255; 32], Big::from(1).bytes(), Big::two_to(254).bytes()];
    for k in edges {
        for u in [nine(), p().sub(&Big::from(2)).bytes(), Big::from(2).bytes()] {
            assert_eq!(x25519(&k, &u), slow(&k, &u));
        }
    }
}

/// A key u from p to 2^255 - 1 means u - p; the highest bit means nothing.
#[test]
fn other_forms_of_a_key() {
    let mut rng = Rng(6);
    for i in 0..19 {
        let (k, small) = (rng.array(), Big::from(i).bytes());
        let mut u: [u8; 32] = p().add(&Big::from(i)).bytes();
        let r = x25519(&k, &small);
        assert_eq!(x25519(&k, &u), r, "p + {i}");
        assert_eq!(slow(&k, &u), r, "p + {i}");
        u[31] |= 128;
        assert_eq!(x25519(&k, &u), r, "2^255 + p + {i}");
    }
    for _ in 0..20 {
        let (k, mut u) = (rng.array(), rng.array());
        let r = x25519(&k, &u);
        u[31] ^= 128;
        assert_eq!(x25519(&k, &u), r);
    }
}

/// The points of order 1, 2, 4 and 8 (curve and twist), in all their forms, are refused.
#[test]
fn small_order() {
    let mut points = vec![Big::from(0), Big::from(1), p().sub(&Big::from(1)), p(), p().add(&Big::from(1))];
    points.push(Big::of(&hexn::<32>("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800")));
    points.push(Big::of(&hexn::<32>("5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157")));
    let mut rng = Rng(7);
    for u in points {
        let mut u: [u8; 32] = u.bytes();
        for _ in 0..2 {
            assert_eq!(x25519(&rng.array(), &u), [0; 32]);
            assert_eq!(Secret::new().agree(&u), None);
            u[31] ^= 128;
        }
    }
}

/// RFC 7748, section 5.2
#[test]
fn rfc_function() {
    let one = |k, u, r| assert_eq!(x25519(&hexn(k), &hexn(u)), hexn::<32>(r));
    one(
        "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
        "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
        "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
    );
    one(
        "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
        "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
        "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957",
    );
    assert_eq!(again_and_again(1), hexn("422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079"));
    assert_eq!(again_and_again(1000), hexn("684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51"));
}

fn again_and_again(n: usize) -> [u8; 32] {
    (0..n).fold((nine(), nine()), |(k, u), _| (x25519(&k, &u), k)).0
}

#[test]
#[ignore = "about a minute"]
fn rfc_million() {
    assert_eq!(again_and_again(1_000_000), hexn("7c3911e0ab2586fd864497297e575e6f3bc601c0883c30df5f4dd2d24f665424"));
}

/// RFC 7748, section 6.1
#[test]
fn rfc_exchange() {
    let secret = |k| Secret::from(hexn(k));
    let a = secret("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let b = secret("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
    let (pa, pb) = (a.public(), b.public());
    assert_eq!(pa, hexn("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"));
    assert_eq!(pb, hexn("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"));
    let k = Some(hexn("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"));
    assert_eq!((a.agree(&pb), b.agree(&pa)), (k, k));
}

#[test]
fn new_keys_agree() {
    for _ in 0..50 {
        let (a, b) = (Secret::new(), Secret::new());
        let (pa, pb) = (a.public(), b.public());
        assert!(pa != pb);
        assert!(a.agree(&pb).is_some_and(|k| Some(k) == b.agree(&pa)));
    }
}

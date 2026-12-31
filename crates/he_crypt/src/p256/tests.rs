use super::*;
use crate::testing::{hex, hexn, Big, Rng};

fn big(b: &[u8; 32]) -> Big {
    Big::of(&b.iter().rev().copied().collect::<Vec<_>>())
}

fn small(b: &Big) -> [u8; 32] {
    let mut b = b.bytes::<32>();
    b.reverse();
    b
}

/// 0, 1, 2, the modulus and 2^256 from below, limbs of ones and zeros, and random numbers
fn numbers(m: Limbs, rng: &mut Rng) -> Vec<[u8; 32]> {
    let m = Big::of(&m.iter().flat_map(|l| l.to_le_bytes()).collect::<Vec<_>>());
    let near = |x: &Big| (1..4).map(|d| small(&x.sub(&Big::from(d)))).collect::<Vec<_>>();
    let mut o: Vec<[u8; 32]> = (0..3).map(|x| small(&Big::from(x))).collect();
    o.extend([near(&m), near(&Big::two_to(256))].concat());
    o.extend((0..3).map(|d| small(&m.add(&Big::from(d)))));
    o.extend((1..15).map(|k| std::array::from_fn(|i| if k >> (i / 8) & 1 == 1 { 255 } else { 0 })));
    o.extend((0..60).map(|_| rng.array()));
    o
}

fn arithmetic<M: Modulus>(seed: u64) {
    let m = Big::of(&M::M.iter().flat_map(|l| l.to_le_bytes()).collect::<Vec<_>>());
    let all = numbers(M::M, &mut Rng(seed));
    for a in &all {
        let x = big(a).rem(&m);
        assert_eq!(Num::<M>::of(a).map(|n| n.bytes()), (big(a) < m).then_some(*a));
        let na = Num::<M>::reduced(a);
        assert_eq!(na.bytes(), small(&x));
        assert_eq!(na.is_zero(), x == Big::from(0));
        assert_eq!(big(&na.invert().bytes()).mul(&x).rem(&m), Big::from((x != Big::from(0)) as u128));
        for b in &all {
            let (y, nb) = (big(b).rem(&m), Num::<M>::reduced(b));
            assert_eq!((na + nb).bytes(), small(&x.add(&y).rem(&m)));
            assert_eq!((na - nb).bytes(), small(&x.add(&m).sub(&y).rem(&m)));
            assert_eq!((na * nb).bytes(), small(&x.mul(&y).rem(&m)));
            assert_eq!(na.is(nb), x == y);
        }
    }
}

#[test]
fn fields() {
    arithmetic::<P>(1);
    arithmetic::<N>(2);
}

/// The group as in the textbook: slopes, and a case for everything. `None` is the neutral point.
type Affine = Option<(Big, Big)>;

fn textbook(a: &Affine, b: &Affine) -> Affine {
    let p = Big::of(&P::M.iter().flat_map(|l| l.to_le_bytes()).collect::<Vec<_>>());
    let (Some((x1, y1)), Some((x2, y2))) = (a, b) else { return a.clone().or(b.clone()) };
    let less = |a: &Big, b: &Big| a.add(&p).sub(b).rem(&p);
    let (above, below) = if x1 != x2 {
        (less(y2, y1), less(x2, x1))
    } else if y1 == y2 && *y1 != Big::from(0) {
        (less(&x1.mul(x1).mul(&Big::from(3)).rem(&p), &Big::from(3)), y1.add(y1).rem(&p))
    } else {
        return None;
    };
    // proposed by the code under test, but proven here
    let i = big(&Num::<P>::reduced(&small(&below)).invert().bytes());
    assert_eq!(i.mul(&below).rem(&p), Big::from(1));
    let slope = above.mul(&i).rem(&p);
    let x3 = less(&less(&slope.mul(&slope).rem(&p), x1), x2);
    let y3 = less(&slope.mul(&less(x1, &x3)).rem(&p), y1);
    Some((x3, y3))
}

fn plain(p: Point) -> Affine {
    let [x, y] = p.affine();
    (!p.z.is_zero()).then(|| (big(&x.bytes()), big(&y.bytes())))
}

fn textbook_times(g: &Affine, k: &[u8; 32]) -> Affine {
    let k = big(k);
    (0..256).rev().fold(None, |r, i| {
        let r = textbook(&r, &r);
        if k.bit(i) { textbook(&r, g) } else { r }
    })
}

#[test]
fn points() {
    let (g, b, mut rng) = (Point::base(), Num::reduced(&B), Rng(3));
    let minus = |p: Point| Point { y: Num::ZERO - p.y, ..p };
    // the same points with other z
    let scaled = |p: Point, s: [u8; 32]| [p.x, p.y, p.z].map(|c| c * Num::reduced(&s));
    let mut all = vec![NEUTRAL, g, minus(g)];
    for _ in 0..5 {
        let p = g.times(Num::reduced(&rng.array()));
        let [x, y, z] = scaled(p, rng.array());
        all.extend([p, minus(p), Point { x, y, z }, p.double(b)]);
    }
    for p in &all {
        assert_eq!(plain(p.double(b)), textbook(&plain(*p), &plain(*p)));
        for q in &all {
            assert_eq!(plain(p.add(*q, b)), textbook(&plain(*p), &plain(*q)));
        }
    }
}

#[test]
fn multiples() {
    let mut rng = Rng(4);
    let g = plain(Point::base());
    for k in numbers(N::M, &mut rng).iter().take(35) {
        let k = Num::<N>::reduced(k);
        assert_eq!(plain(Point::base().times(k)), textbook_times(&g, &k.bytes()));
        let q = Point::base().times(Num::reduced(&rng.array()));
        assert_eq!(plain(q.times(k)), textbook_times(&plain(q), &k.bytes()));
    }
}

/// RFC 6979, appendix A.2.5: the key pair, and SHA-256 of "sample" and "test"
#[test]
fn rfc6979() {
    let key = SigningKey::of(&hexn("C9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721")).unwrap();
    let public = "0460FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB67903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299";
    assert_eq!(key.public().to_vec(), hex(public));
    for (message, k, rs) in [
        (
            "sample",
            "A6E3C57DD01ABE90086538398355DD4C3B17AA873382B0F24D6129493D8AAD60",
            "EFD48B2AACB6A8FD1140DD9CD45E81D69D2C877B56AAF991C34D0EA84EAF3716F7CB1C942D657C41D436C7A1B6E29F65F3E900DBB9AFF4064DC4AB2F843ACDA8",
        ),
        (
            "test",
            "D16B6AE827F17175E040871A1C7EC3500192C4C92677336EC2537ACAEE0008E0",
            "F1ABB023518351CD71D881567B1EA663ED3EFCF6C5132B354F28D3B0B7D38367019F4113742A2B14BD25926B49C649155F267E60D3814B4C0CC84250E46F0083",
        ),
    ] {
        let z = Num::<N>::reduced(&sha256(message.as_bytes()));
        assert_eq!(Nonces::new(&key.bytes(), &z.bytes()).next(), hexn(k));
        assert_eq!(key.sign(message.as_bytes()).to_vec(), hex(rs));
        assert!(p256_verify(key.public(), message.as_bytes(), &hexn(rs)));
    }
}

#[test]
fn keys_and_signatures() {
    for bad in [[0; 32], small(&big(&[255; 32]))] {
        assert!(SigningKey::of(&bad).is_none());
    }
    let n: Vec<u8> = N::M.iter().rev().flat_map(|l| l.to_be_bytes()).collect();
    assert!(SigningKey::of(&n.try_into().unwrap()).is_none());
    let mut rng = Rng(5);
    for i in 0..20 {
        let (key, message) = (SigningKey::of(&rng.array()).unwrap(), rng.bytes(i * 7));
        let signature = key.sign(&message);
        assert!(p256_verify(key.public(), &message, &signature));
        assert!(!p256_verify(SigningKey::new().public(), &message, &signature));
        assert!(!p256_verify(key.public(), &[&message[..], &[0]].concat(), &signature));
        let (mut s, mut p) = (signature, *key.public());
        s[rng.below(64)] ^= 1 << rng.below(8);
        p[rng.below(65)] ^= 1 << rng.below(8);
        assert!(!p256_verify(key.public(), &message, &s));
        assert!(!p256_verify(&p, &message, &signature));
    }
}

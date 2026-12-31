//! `#[derive(Yml)]`: reading to the expected values, writing reads back, errors name the key path and line.
use crate::yml::{from_str, from_value, to_string, to_value};
use crate::{Mapping, Value, Yml, YmlKeys};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Default, Yml)]
#[rec(strict)]
struct Top {
    #[rec(required)]
    species: String,
    name: String,
    #[rec("out-dir")]
    out: PathBuf,
    note: Option<String>,
    n: u32,
    neg: i64,
    small: u8,
    ratio: f64,
    tiny: f32,
    flag: bool,
    range: [f64; 2],
    pairs: Vec<(String, u32)>,
    groups: Vec<Group>,
    deg: Deg,
    alt: Option<Deg>,
    boxed: Box<Deg>,
    map: BTreeMap<String, u32>,
    extra: Value,
    block: Mapping,
    kind: Kind,
    kinds: Vec<Kind>,
    text: String,
    #[rec(skip)]
    cache: u64,
}

#[derive(Debug, Default, Yml)]
struct Group {
    name: String,
    samples: Vec<String>,
    weight: Option<f64>,
}

#[derive(Debug, Default, Yml)]
#[rec(strict)]
struct Deg {
    perm: u32,
    fdr: f64,
    tests: Vec<String>,
    lfc: Option<[f64; 2]>,
}

#[derive(Debug, Default, PartialEq, Yml)]
enum Kind {
    #[default]
    #[rec("plain")]
    Plain,
    #[rec("fancy-x")]
    Fancy,
}

const FULL: &str = "\
species: mm39
name: 1.50
out-dir: /data/run
note: 0x10
n: 7
neg: -3
small: 255
ratio: 2
tiny: 0.1
flag: true
range: [0.5, .inf]
pairs:
- [a, 1]
- [b, 2]
groups:
- name: A
  samples: [s1, s2]
- name: B
  samples:
  - s3
  weight: .nan
deg:
  perm: 1000
  fdr: 0.05
  tests: [wald, lrt]
  lfc: [-1, 1]
alt: {perm: 3}
boxed:
  fdr: 1e-3
map:
  x: 1
  2: 3
extra: [1, {b: c}, ~, 'q']
block:
  k: v
  n: [1, 2]
kind: fancy-x
kinds: [plain, fancy-x]
text: |
  line 1
  line 2
";

/// `t` read as `T`: its Debug text contains each of `want` (`;`-separated), or it is refused when `want` is `ERR`
fn reads<T: crate::FromYml + std::fmt::Debug>(t: &str, want: &str) {
    match from_str::<T>(t) {
        Ok(x) => {
            let d = format!("{x:?}");
            for w in want.split(';') {
                assert!(d.contains(w), "{w:?} not in {d}\n--- {t}");
            }
        }
        Err(e) => assert_eq!(want, ERR, "{e}\n--- {t}"),
    }
}
const ERR: &str = "error";

/// each text: what its Debug text contains, or `ERR`
const CASES: &[(&str, &str)] = &[
    ("species: x", "species: \"x\", name: \"\", out: \"\", note: None, n: 0;extra: Null, block: Mapping { m: [] }, kind: Plain"),
    ("species: x\nname: 123", "name: \"123\""),
    ("species: x\nname: true", "name: \"true\""),
    ("species: x\nname: 1e5", "name: \"1e5\""),
    ("species: x\nnote: ~", "note: None"),
    ("species: x\nnote:", "note: None"),
    ("species: x\nn: 2.0", ERR),
    ("species: x\nn: -1", ERR),
    ("species: x\nsmall: 256", ERR),
    ("species: x\nratio: '2'", ERR),
    ("species: x\nflag: yes", ERR),
    ("species: x\nrange: [1]", ERR),
    ("species: x\nrange: [1, 2, 3]", ERR),
    ("species: x\nkind: other", ERR),
    ("species: x\nkind: Fancy", ERR),
    ("species: x\nbogus: 1", ERR),
    ("species: x\ndeg: {bogus: 1}", ERR),
    ("species: x\ngroups:\n- name: A\n  other: 1", "groups: [Group { name: \"A\", samples: [], weight: None }]"),
    ("species: x\npairs: [[a, 1.5]]", ERR),
    ("species: x\ncache: 5", ERR),
    ("species: x\nextra: {a: 1}\nblock: {}", "extra: Mapping(Mapping { m: [(String(\"a\"), Number(Number(PosInt(1))))] }), block: Mapping { m: [] }"),
    ("species: x\ntext: |-\n  a\n\n  b\n", "text: \"a\\n\\nb\""),
    ("species: x\nmap: {}", "map: {}"),
    ("species: x\nalt:\n  tests: [a]\n  lfc: [0, .inf]", "alt: Some(Deg { perm: 0, fdr: 0.0, tests: [\"a\"], lfc: Some([0.0, inf]) })"),
];

#[test]
fn reads_to_values() {
    reads::<Top>(FULL, "name: \"1.50\", out: \"/data/run\", note: Some(\"0x10\"), n: 7, neg: -3, small: 255, ratio: 2.0, tiny: 0.1, flag: true, range: [0.5, inf], pairs: [(\"a\", 1), (\"b\", 2)]");
    for (t, want) in CASES {
        reads::<Top>(t, want);
    }
    reads::<Vec<Group>>("- name: a\n- samples: [x]", "[Group { name: \"a\", samples: [], weight: None }, Group { name: \"\", samples: [\"x\"], weight: None }]");
    reads::<BTreeMap<String, Deg>>("a: {perm: 1}\nb: {fdr: .5}", "{\"a\": Deg { perm: 1, fdr: 0.0, tests: [], lfc: None }, \"b\": Deg { perm: 0, fdr: 0.5, tests: [], lfc: None }}");
    reads::<Kind>("plain", "Plain");
}

fn dbg<T: std::fmt::Debug>(x: &T) -> String {
    format!("{x:?}")
}

#[test]
fn writes_read_back() {
    let a: Top = from_str(FULL).unwrap();
    let t = to_string(&a).unwrap();
    let b: Top = from_str(&t).unwrap_or_else(|e| panic!("{e}\n{t}"));
    assert_eq!(dbg(&a), dbg(&b), "\n{t}");
    // field order kept, None left out, skipped field absent, block text kept
    let keys: Vec<&str> = t.lines().filter(|l| !l.starts_with([' ', '-'])).filter_map(|l| l.split(':').next()).collect();
    assert_eq!(keys, Top::KEYS.iter().copied().filter(|k| *k != "cache").collect::<Vec<_>>());
    assert!(t.contains("text: |\n  line 1\n  line 2\n"), "{t}");
    assert!(t.contains("tiny: 0.1\n"), "{t}");
    let d = Top { species: "s".into(), ..Default::default() };
    let t = to_string(&d).unwrap();
    assert!(!t.contains("note:") && !t.contains("alt:") && !t.contains("cache"), "{t}");
    assert_eq!(dbg(&from_value::<Top>(&to_value(&d)).unwrap()), dbg(&d));
}

#[test]
fn keys_and_text() {
    assert_eq!(Top::KEYS.len(), 22);
    assert_eq!(Top::KEYS[2], "out-dir");
    assert!(!Top::KEYS.contains(&"cache"));
    assert_eq!(from_str::<Top>("species: x").unwrap().cache, 0);
    assert_eq!(Deg::KEYS, &["perm", "fdr", "tests", "lfc"]);
    assert_eq!(Kind::KEYS, &["plain", "fancy-x"]);
    let a: Top = from_str(FULL).unwrap();
    // a string takes a scalar as written; null is the empty text, the empty list, the default struct
    assert_eq!((a.name.as_str(), a.note.as_deref()), ("1.50", Some("0x10")));
    assert_eq!(a.map.get("2"), Some(&3));
    let b: Top = from_str("species:\ngroups:\ndeg:\nblock:\n").unwrap();
    assert!(b.species.is_empty() && b.groups.is_empty() && b.deg.perm == 0 && b.block.is_empty());
    assert!(a.groups[1].weight.unwrap().is_nan() && a.range[1] == f64::INFINITY);
}

/// the error's text contains `msg` and it is on `line`
fn err<T: crate::FromYml + std::fmt::Debug>(t: &str, msg: &str, line: usize) {
    let e = from_str::<T>(t).unwrap_err();
    assert!(e.to_string().contains(msg), "{e}\n--- {t}");
    assert_eq!(e.line(), Some(line), "{e}\n--- {t}");
}

#[test]
fn errors_name_key_and_line() {
    err::<Top>("species: x\nn: 1.5\n", "n: expected an integer, got 1.5", 2);
    err::<Top>("species: x\ndeg:\n  fdr: 1\n  perm: 1.5\n", "deg.perm: expected an integer, got 1.5", 4);
    err::<Top>("species: x\nsmall: 256\n", "small: 256 is out of range (0..=255)", 2);
    err::<Top>("species: x\nneg: 1e3\n", "neg: expected an integer, got 1e3", 2);
    err::<Top>("name: x\nn: 1\n", "missing required key `species`", 1);
    err::<Top>("species: x\n\nbogus: 1\n", "bogus: unknown key (known: species, name, out-dir", 3);
    err::<Top>("species: x\nalt:\n  perm: 1\n  bogus: 1\n", "alt.bogus: unknown key", 4);
    err::<Top>("species: x\ngroups:\n- name: a\n- name: b\n  weight: x\n", "groups[1].weight: expected a number, got the text \"x\"", 5);
    err::<Top>("species: x\nkind: other\n", "kind: unknown value `other` (one of: plain, fancy-x)", 2);
    err::<Top>("species: x\nrange: [1]\n", "range: expected a list of 2, got 1 items", 2);
    err::<Top>("species: x\nflag: yes\n", "flag: expected true or false, got the text \"yes\"", 2);
    err::<Top>("species: [x]\n", "species: expected text, got a list", 1);
    err::<Top>("species: x\nmap:\n  a: 1\n  b: -1\n", "map.b: -1 is out of range", 4);
    err::<Top>("species: x\npairs:\n- [a, 1]\n- [b, x]\n", "pairs[1][1]: expected an integer", 4);
    // Group is not strict: unknown keys are left to other readers
    assert!(from_str::<Group>("name: a\nother: 1").is_ok());
}

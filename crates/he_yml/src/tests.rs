use super::*;
use std::collections::BTreeMap;

/// one canonical text for a value: the type of every scalar spelled out
fn canon(v: &Value) -> String {
    match v {
        Value::Null => "~".into(),
        Value::Bool(b) => format!("b:{b}"),
        Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
            (Some(u), _, _) => format!("i:{u}"),
            (None, Some(i), _) => format!("i:{i}"),
            (_, _, Some(f)) if f.is_nan() => "f:nan".into(),
            (_, _, Some(f)) => format!("f:{f:?}"),
            _ => "?".into(),
        },
        Value::String(s) => format!("s:{s:?}"),
        Value::Sequence(q) => format!("[{}]", q.iter().map(canon).collect::<Vec<_>>().join(",")),
        Value::Mapping(m) => format!("{{{}}}", m.iter().map(|(k, v)| format!("{}={}", canon(k), canon(v))).collect::<Vec<_>>().join(",")),
    }
}

/// `t` reads to `want` (canonical text), or is refused when `want` is `ERR`
fn reads(t: &str, want: &str) {
    match from_str::<Value>(t) {
        Ok(v) => assert_eq!(canon(&v), want, "\n--- text:\n{t}"),
        Err(e) => assert_eq!(want, ERR, "{e}\n--- text:\n{t}"),
    }
}
const ERR: &str = "error";

/// YAML 1.2 core schema, as serde_yaml 0.9 resolves plain scalars
const SCALARS: &[(&str, &str)] = &[
    ("1", "i:1"),
    ("-1", "i:-1"),
    ("+1", "i:1"),
    ("0", "i:0"),
    ("-0", "i:0"),
    ("0x1F", "i:31"),
    ("0o17", "i:15"),
    ("0b101", "i:5"),
    ("007", "s:\"007\""),
    ("-01", "s:\"-01\""),
    ("1.5", "f:1.5"),
    ("-1.5", "f:-1.5"),
    ("1e5", "f:100000.0"),
    ("1E-3", "f:0.001"),
    (".5", "f:0.5"),
    ("1.", "f:1.0"),
    ("+.inf", "f:inf"),
    ("-.inf", "f:-inf"),
    (".NaN", "f:nan"),
    (".nan", "f:nan"),
    ("inf", "s:\"inf\""),
    ("nan", "s:\"nan\""),
    ("infinity", "s:\"infinity\""),
    ("yes", "s:\"yes\""),
    ("no", "s:\"no\""),
    ("on", "s:\"on\""),
    ("off", "s:\"off\""),
    ("y", "s:\"y\""),
    ("~", "~"),
    ("null", "~"),
    ("Null", "~"),
    ("NULL", "~"),
    ("nULL", "s:\"nULL\""),
    ("True", "b:true"),
    ("TRUE", "b:true"),
    ("tRUE", "s:\"tRUE\""),
    ("false", "b:false"),
    ("1_000", "s:\"1_000\""),
    ("12:30", "s:\"12:30\""),
    ("2026-11-28T19:01:53Z", "s:\"2026-11-28T19:01:53Z\""),
    ("18446744073709551615", "i:18446744073709551615"),
    ("-9223372036854775808", "i:-9223372036854775808"),
    ("1.0e+3", "f:1000.0"),
    ("0.1", "f:0.1"),
    ("3.", "f:3.0"),
    ("1e", "s:\"1e\""),
    ("e1", "s:\"e1\""),
    ("-", "error"),
    ("a b", "s:\"a b\""),
    ("fr-firststrand", "s:\"fr-firststrand\""),
    ("0x", "s:\"0x\""),
    ("0xZZ", "s:\"0xZZ\""),
    ("+0x10", "i:16"),
    ("-0x10", "i:-16"),
    ("0.", "f:0.0"),
    ("00", "s:\"00\""),
    ("0.0", "f:0.0"),
    ("1.2.3", "s:\"1.2.3\""),
];

#[test]
fn scalars_resolve() {
    for (s, want) in SCALARS {
        let want = if *want == ERR { ERR.to_string() } else { format!("{{s:\"x\"={want}}}") };
        reads(&format!("x: {s}"), &want);
    }
}

const STRUCTURE: &[(&str, &str)] = &[
    ("a: 1\nb:\n  c: 2\n  d: [1, 2, {e: 3}]\n", "{s:\"a\"=i:1,s:\"b\"={s:\"c\"=i:2,s:\"d\"=[i:1,i:2,{s:\"e\"=i:3}]}}"),
    ("run:\n  groups:\n  - name: A\n    samples:\n    - s1\n    - s2\n  - name: B\n    samples: []\n", "{s:\"run\"={s:\"groups\"=[{s:\"name\"=s:\"A\",s:\"samples\"=[s:\"s1\",s:\"s2\"]},{s:\"name\"=s:\"B\",s:\"samples\"=[]}]}}"),
    ("- a\n- - b\n  - c\n- d: 1\n  e: 2\n-\n  f: 3\n", "[s:\"a\",[s:\"b\",s:\"c\"],{s:\"d\"=i:1,s:\"e\"=i:2},{s:\"f\"=i:3}]"),
    ("x: {a: 1, b: [x, y],\n  c: 'q, r',\n  d: \"e: f\"}\ny: 2\n", "{s:\"x\"={s:\"a\"=i:1,s:\"b\"=[s:\"x\",s:\"y\"],s:\"c\"=s:\"q, r\",s:\"d\"=s:\"e: f\"},s:\"y\"=i:2}"),
    ("t: |\n  line 1\n  line 2\n\nu: |-\n  a\n\n  b\n\nv: |+\n  k\n\n\nw: 1\n", "{s:\"t\"=s:\"line 1\\nline 2\\n\",s:\"u\"=s:\"a\\n\\nb\",s:\"v\"=s:\"k\\n\\n\\n\",s:\"w\"=i:1}"),
    ("# c\na: 1 # c\nb: 'x # y' # c\nc: \"q\\tr\\u00e9\" \nd: it's\ne: http://x.y/z#frag\nf: a#b\n", "{s:\"a\"=i:1,s:\"b\"=s:\"x # y\",s:\"c\"=s:\"q\\tré\",s:\"d\"=s:\"it's\",s:\"e\"=s:\"http://x.y/z#frag\",s:\"f\"=s:\"a#b\"}"),
    ("k:\nl: ~\nm: ''\nn: \"\"\n", "{s:\"k\"=~,s:\"l\"=~,s:\"m\"=s:\"\",s:\"n\"=s:\"\"}"),
    ("- |\n  text in a list\n- x\n", "[s:\"text in a list\\n\",s:\"x\"]"),
    ("'quoted key': 1\n\"k 2\": 2\n3: three\ntrue: t\n", "{s:\"quoted key\"=i:1,s:\"k 2\"=i:2,i:3=s:\"three\",b:true=s:\"t\"}"),
    ("a:\n  - 1\n  - 2\nb: 3\n", "{s:\"a\"=[i:1,i:2],s:\"b\"=i:3}"),
    ("---\na: 1\n", "{s:\"a\"=i:1}"),
    ("", "~"),
    ("# only a comment\n", "~"),
    ("plain", "s:\"plain\""),
    ("[1, 2]", "[i:1,i:2]"),
    ("a: [ ]\nb: { }\n", "{s:\"a\"=[],s:\"b\"={}}"),
    ("a: 'it''s'\n", "{s:\"a\"=s:\"it's\"}"),
    ("a:    spaced   \n", "{s:\"a\"=s:\"spaced\"}"),
    ("a: b\r\nc: d\r\n", "{s:\"a\"=s:\"b\",s:\"c\"=s:\"d\"}"),
    ("nested:\n    deep:\n        x: 1\n    y: 2\n", "{s:\"nested\"={s:\"deep\"={s:\"x\"=i:1},s:\"y\"=i:2}}"),
    ("a: x\n  y\n\n  z\nb: 1\n", "{s:\"a\"=s:\"x y\\nz\",s:\"b\"=i:1}"),
    ("a: 'one\n  two'\nb: 'x\n\n  y'\n", "{s:\"a\"=s:\"one two\",s:\"b\"=s:\"x\\ny\"}"),
    ("a: \"one \\\n  two\"\nb: \"p\n  q\" # c\n", "{s:\"a\"=s:\"one two\",s:\"b\"=s:\"p q\"}"),
    ("a:\n  long\n  text\nb: 2\n", "{s:\"a\"=s:\"long text\",s:\"b\"=i:2}"),
    ("- item\n  continued\n- next\n", "[s:\"item continued\",s:\"next\"]"),
    ("note: '115 rerun of the legacy analysis: DEG converted, AS\n    by as_combine on the legacy output (20rmats/NF_v_DCM)'\nx: 1\n", "{s:\"note\"=s:\"115 rerun of the legacy analysis: DEG converted, AS by as_combine on the legacy output (20rmats/NF_v_DCM)\",s:\"x\"=i:1}"),
    ("cmd: python3 /x/contam_scan.py --proj S.proj.yml --panels /p/mm\n    3 --min-sf 50 --call-delta 2\ncwd: /home\n", "{s:\"cmd\"=s:\"python3 /x/contam_scan.py --proj S.proj.yml --panels /p/mm 3 --min-sf 50 --call-delta 2\",s:\"cwd\"=s:\"/home\"}"),
    ("a: 1\n  # comment\nb: 2\n", "{s:\"a\"=i:1,s:\"b\"=i:2}"),
];

#[test]
fn structure_reads() {
    for (t, want) in STRUCTURE {
        reads(t, want);
    }
}

#[test]
fn unsupported_is_an_error_with_its_line() {
    for (t, line) in [("a: 1\nb: &x 2\n", 2), ("a: *x\n", 1), ("a: !t 1\n", 1), ("a: >\n  x\n", 1), ("a: 1\n---\nb: 2\n", 2), ("a: 1\na: 2\n", 2), ("a: x\n  y: z\n", 2),("a:\n\tb: 1\n", 2)] {
        let e = from_str::<Value>(t).unwrap_err();
        assert_eq!(e.line(), Some(line), "{t:?}: {e}");
    }
}

#[derive(Debug, Default, PartialEq, Yml)]
#[rec(strict)]
struct Cfg {
    #[rec(required)]
    name: String,
    note: Option<String>,
    ratio: f64,
    n: u32,
    list: Vec<String>,
    flag: bool,
    kind: Kind,
    block: Option<Mapping>,
    any: Option<Value>,
}

#[derive(Debug, Default, PartialEq, Yml)]
enum Kind {
    #[default]
    #[rec("plain")]
    Plain,
    #[rec("fancy")]
    Fancy,
}

/// the value of each text (Debug), or `ERR`
const TYPED: &[(&str, &str)] = &[
    ("name: x", "Cfg { name: \"x\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: 123", "Cfg { name: \"123\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: 1.50", "Cfg { name: \"1.50\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: true", "Cfg { name: \"true\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: ~", "Cfg { name: \"\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name:", "Cfg { name: \"\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: ''", "Cfg { name: \"\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: x\nnote:", "Cfg { name: \"x\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: x\nnote: 0x10", "Cfg { name: \"x\", note: Some(\"0x10\"), ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: x\nratio: 2", "Cfg { name: \"x\", note: None, ratio: 2.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: x\nratio: '2'", "error"),
    ("name: x\nn: 2.0", "error"),
    ("name: x\nn: -1", "error"),
    ("name: x\nlist: [a, 1, true]", "Cfg { name: \"x\", note: None, ratio: 0.0, n: 0, list: [\"a\", \"1\", \"true\"], flag: false, kind: Plain, block: None, any: None }"),
    ("name: x\nlist: a", "error"),
    ("name: x\nflag: yes", "error"),
    ("name: x\nkind: fancy", "Cfg { name: \"x\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Fancy, block: None, any: None }"),
    ("name: x\nkind: other", "error"),
    ("name: x\nblock:", "Cfg { name: \"x\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: None }"),
    ("name: x\nblock: {a: 1}", "Cfg { name: \"x\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: Some(Mapping { m: [(String(\"a\"), Number(Number(PosInt(1))))] }), any: None }"),
    ("name: x\nany: [1, {b: c}]", "Cfg { name: \"x\", note: None, ratio: 0.0, n: 0, list: [], flag: false, kind: Plain, block: None, any: Some(Sequence([Number(Number(PosInt(1))), Mapping(Mapping { m: [(String(\"b\"), String(\"c\"))] })])) }"),
    ("name: x\nbad: 1", "error"),
    ("note: x", "error"),
];

#[test]
fn typed_reads() {
    for (t, want) in TYPED {
        match from_str::<Cfg>(t) {
            Ok(v) => assert_eq!(format!("{v:?}"), *want, "\n--- {t}"),
            Err(e) => assert_eq!(*want, ERR, "{e}\n--- {t}"),
        }
    }
    let p: Vec<(String, u32)> = from_str("- [a, 1]\n- [b, 2]").unwrap();
    assert_eq!(p, [("a".to_string(), 1), ("b".to_string(), 2)]);
    let m: BTreeMap<String, Vec<u32>> = from_str("x: [1, 2]\n2: []").unwrap();
    assert_eq!(m, [("2".to_string(), vec![]), ("x".to_string(), vec![1, 2])].into());
}

#[test]
fn errors_name_the_line() {
    let e = from_str::<Cfg>("name: x\nn: 1\nbad: 1\n").unwrap_err();
    assert_eq!(e.line(), Some(3), "{e}");
    let e = from_str::<Cfg>("name: x\nlist:\n- a\n- [b]\n").unwrap_err();
    assert_eq!(e.line(), Some(4), "{e}");
}

/// written text reads back to the value
fn round(v: &Value) {
    let t = to_string(v).unwrap();
    let back: Value = from_str(&t).unwrap_or_else(|e| panic!("{e}\n{t}"));
    assert_eq!(canon(&back), canon(v), "\n--- written:\n{t}");
}

#[test]
fn writes_read_back() {
    let strings = [
        "", " ", "x", "1", "007", "true", "yes", "null", "~", "- a", "-a", "a: b", "a:b", "a #b", "a#b", "#a", "'q'", "\"q\"", "it's", "[x]", "{x}", "x, y", "&a", "*a", "!a",
        "|", ">", "%", "@", "`", "line\nbreak", "ends\n", "two\n\n", "\n lead", " lead", "trail ", "tab\there", "ctl\u{1}x", "é ü 中", "---", "...", "a\n\nb", "-", "?", ":",
        "1.5", ".inf", "0x10", "C:\\path\\x", "E:/data/x", "x: y\nz",
    ];
    for s in strings {
        let mut m = Mapping::new();
        m.insert(Value::from("k"), Value::from(s));
        // a key with line breaks would need a complex key `? |-`, which is not read here (and never used)
        if !s.contains('\n') {
            m.insert(Value::from(s), Value::from(1));
        }
        round(&Value::Mapping(m.clone()));
        round(&Value::Sequence(vec![Value::from(s), Value::Mapping(m)]));
    }
    let v: Value = from_str("run:\n  a: 1\n  b: [x, {c: 2.5, d: [], e: {}}]\n  f:\n  - - 1\n    - 2\n  - g: null\n    h: -3\n  t: |-\n    one\n    two\n").unwrap();
    round(&v);
    // serde_yaml 0.9 block style: a list at its key's indentation, empty collections inline, `|-` text
    assert_eq!(to_string(&v).unwrap(), "run:\n  a: 1\n  b:\n  - x\n  - c: 2.5\n    d: []\n    e: {}\n  f:\n  - - 1\n    - 2\n  - g: null\n    h: -3\n  t: |-\n    one\n    two\n");
}

#[derive(Debug, Default, PartialEq, Yml)]
struct Rec {
    name: String,
    x: Option<f64>,
    n: i64,
    tags: Vec<String>,
    kind: Kind,
    inner: BTreeMap<String, u32>,
}

#[test]
fn structs_round_trip() {
    for r in [
        Rec { name: "a".into(), x: Some(1.0), n: -2, tags: vec!["1".into(), "".into(), "x y".into()], kind: Kind::Fancy, inner: [("k".into(), 1)].into() },
        Rec { name: "true".into(), x: None, n: 0, tags: vec![], kind: Kind::Plain, inner: BTreeMap::new() },
    ] {
        let t = to_string(&r).unwrap();
        assert_eq!(from_str::<Rec>(&t).unwrap(), r, "\n{t}");
        assert_eq!(from_value::<Rec>(&to_value(&r)).unwrap(), r);
    }
}

/// every file listed in $YML_CORPUS (one path per line) reads, or is refused, and what we write reads back
#[test]
fn corpus() {
    let Ok(list) = std::env::var("YML_CORPUS") else { return };
    let (mut n, mut refused, mut bad) = (0, Vec::new(), Vec::new());
    for p in std::fs::read_to_string(list).unwrap().lines().filter(|l| !l.trim().is_empty()) {
        let Ok(t) = std::fs::read_to_string(p) else { continue };
        n += 1;
        match from_str::<Value>(&t) {
            Ok(v) => {
                let w = to_string(&v).unwrap();
                if !from_str::<Value>(&w).is_ok_and(|z| canon(&z) == canon(&v)) {
                    bad.push(p.to_string());
                }
            }
            Err(e) => refused.push(format!("{p}: {e}")),
        }
    }
    eprintln!("corpus: {n} files, {} refused, {} do not read back", refused.len(), bad.len());
    for b in refused.iter().chain(&bad).take(40) {
        eprintln!("  {b}");
    }
    assert!(bad.is_empty());
}

#[test]
fn encodings_and_line_breaks() {
    let t = "a: 1\nb: [x, 'é 中']\nc: |\n  l1\n  l2\nd: 'q\n  r'\n";
    let want = "{s:\"a\"=i:1,s:\"b\"=[s:\"x\",s:\"é 中\"],s:\"c\"=s:\"l1\\nl2\\n\",s:\"d\"=s:\"q r\"}";
    assert_eq!(canon(&from_str::<Value>(t).unwrap()), want);
    let u16b = |s: &str, be: bool, bom: bool| -> Vec<u8> {
        let mut v: Vec<u8> = Vec::new();
        if bom {
            v.extend(if be { [0xFE, 0xFF] } else { [0xFF, 0xFE] });
        }
        for u in s.encode_utf16() {
            v.extend(if be { u.to_be_bytes() } else { u.to_le_bytes() });
        }
        v
    };
    let crlf = t.replace('\n', "\r\n");
    let cr = t.replace('\n', "\r");
    let variants: Vec<(&str, Vec<u8>)> = vec![
        ("utf8", t.as_bytes().to_vec()),
        ("utf8 bom", [&[0xEF, 0xBB, 0xBF][..], t.as_bytes()].concat()),
        ("crlf", crlf.as_bytes().to_vec()),
        ("cr", cr.as_bytes().to_vec()),
        ("utf16le bom crlf", u16b(&crlf, false, true)),
        ("utf16le", u16b(t, false, false)),
        ("utf16be bom", u16b(t, true, true)),
        ("utf16be", u16b(t, true, false)),
    ];
    for (name, b) in &variants {
        let v: Value = from_slice(b).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(canon(&v), want, "{name}");
    }
    assert_eq!(canon(&from_str::<Value>(&cr).unwrap()), want, "from_str with \r");
    assert_eq!(decode(&u16b("x: 1\r\n", false, true)).unwrap(), "x: 1\n");
    // GBK bytes in a comment on line 2: refused, the line named
    let e = from_slice::<Value>(b"a: 1\n# \xD6\xD0\xCE\xC4\nb: 2\n").unwrap_err();
    assert_eq!(e.line(), Some(2), "{e}");
    assert!(e.to_string().contains("UTF-8"), "{e}");
}

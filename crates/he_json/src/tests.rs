use crate::*;
use std::collections::BTreeMap;

#[derive(Json, Clone, Debug, PartialEq, Default)]
enum Kind {
    #[default]
    A,
    #[rec("b-side")]
    B,
}

#[derive(Json, Clone, Debug, PartialEq)]
struct Job {
    #[rec(required)]
    pid: u32,
    #[rec("intervalMinutes")]
    every: i64,
    name: String,
    kind: Kind,
    of: Option<Box<Job>>,
    env: BTreeMap<String, (f64, Vec<bool>)>,
}

impl Default for Job {
    fn default() -> Self {
        Job { pid: 0, every: 5, name: "none".into(), kind: Kind::A, of: None, env: BTreeMap::new() }
    }
}

#[test]
fn typed() {
    let j: Job = from_str(r#"{"pid": 7, "of": {"pid": 8, "kind": "b-side", "intervalMinutes": -2}, "env": {"x": [1, [true]]}, "more": 1}"#).unwrap();
    assert_eq!((j.pid, j.every, j.name.as_str()), (7, 5, "none"));
    assert_eq!(j.of.as_ref().map(|o| (o.pid, o.every, o.kind.clone())), Some((8, -2, Kind::B)));
    assert_eq!(from_str::<Job>(&to_string(&j)).unwrap(), j);
    assert_eq!(from_str::<Job>(&to_string_pretty(&j)).unwrap(), j);
    assert_eq!(from_str::<Job>("{}").unwrap_err().to_string(), "missing required key `pid`");
    assert_eq!(from_str::<Job>(r#"{"pid":1,"env":{"x":[1,[2]]}}"#).unwrap_err().to_string(), "env.x.1.0: expected true or false, got 2");
}

#[test]
fn text() {
    let s = r#"{"a":[1,-2,1.5,1e-7,18446744073709551615,null,true],"q\"\\\n\u0001é😀":{},"b":[]}"#;
    let v: Value = from_str(s).unwrap();
    assert_eq!(v.to_string(), s);
    assert_eq!(from_str::<Value>(r#""\ud83d\ude00\ud83d\/""#).unwrap(), "😀\u{fffd}/");
    for bad in ["", "{", "[1,]", "{\"a\" 1}", "01", "1 2", "\"\n\"", "nul", "-", "\"\\u12\""] {
        assert!(from_str::<Value>(bad).is_err(), "{bad}");
    }
    assert_eq!(from_str::<Value>(r#"{"a":1,"b":2,"a":3}"#).unwrap().to_string(), r#"{"a":3,"b":2}"#);
}

#[test]
fn made() {
    let (k, n, o) = (String::from("k"), 3u32, None::<i32>);
    let mut v = json!({"a": n, "b": [1.5f32, null, {"c": if n > 2 { "x" } else { "y" }}], (k): [n, 2].len(), "o": o, "e": {}, "t": (1, "z"),});
    assert_eq!(v.to_string(), r#"{"a":3,"b":[1.5,null,{"c":"x"}],"k":2,"o":null,"e":{},"t":[1,"z"]}"#);
    v["new"]["deep"] = json!(0.1f32);
    assert_eq!(v["new"].to_string(), r#"{"deep":0.1}"#);
    assert!(v["no"]["where"][3].is_null() && v["a"] == 3 && v["b"][2]["c"] == "x");
}

use super::*;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("he_hvb_test_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn aligned(r: &Reader) {
    let base = r.bytes().as_ptr() as usize;
    assert_eq!(base % 8, 0);
    for c in &r.manifest().columns {
        assert_eq!(c.offset % 8, 0);
    }
}

#[test]
fn every_type_round_trips() {
    let p = tmp("types.hvb");
    {
        let mut w = Writer::create(&p, Kind::Run, "test", "0").unwrap();
        w.meta("title", "t");
        let s = w.section("det/seg/c1");
        s.fingerprint = 0xdead_beef;
        s.inputs = "a=1\nb=2\n".into();
        s.set("report_lfdr", 0.1);
        let mut t = w.table("all", Some("det/seg/c1")).unwrap();
        t.col("u8", &[0u8, 7, 255]).unwrap();
        t.col("u16", &[0u16, 7, u16::MAX]).unwrap();
        t.col("u32", &[0u32, 7, u32::MAX]).unwrap();
        t.col("u64", &[0u64, 7, u64::MAX]).unwrap();
        t.col("i8", &[-1i8, 0, i8::MAX]).unwrap();
        t.col("i16", &[-1i16, 0, i16::MAX]).unwrap();
        t.col("i32", &[-1i32, 0, i32::MAX]).unwrap();
        t.col("i64", &[-1i64, 0, i64::MAX]).unwrap().missing(0);
        t.col("f32", &[1.5f32, f32::NAN, -3.25e-7]).unwrap().dp(2);
        t.col("f64", &[1.0 / 3.0, f64::NAN, -1e300]).unwrap().na("NA");
        t.bool_opt("bool", &[Some(true), None, Some(false)]).unwrap();
        t.q16("q16", &[0.125, f64::NAN, -0.5], 0.001).unwrap();
        t.nlog10p("p", &[0.01, f64::NAN, 0.0]).unwrap();
        t.utf8("utf8", &["a", "", "ä b"]).unwrap();
        t.strs("s", &["x", "y", "x"]).unwrap();
        assert!(t.col("short", &[1u8]).is_err());
        assert!(t.col("u8", &[1u8, 2, 3]).is_err());
        w.finish().unwrap();
    }
    let r = Reader::open(&p).unwrap();
    aligned(&r);
    assert_eq!((r.kind(), r.program(), r.version()), (Some(Kind::Run), "test", "0"));
    assert_eq!(r.meta_get("title"), Some(Value::Str("t".into())));
    let s = r.section("det/seg/c1").unwrap();
    assert_eq!((s.fingerprint(), s.inputs()), (0xdead_beef, "a=1\nb=2\n"));
    assert_eq!(s.get("report_lfdr"), Some(Value::F64(0.1)));
    assert_eq!(r.col::<u8>("all", "u8").unwrap(), [0, 7, 255]);
    assert_eq!(r.col::<u16>("all", "u16").unwrap(), [0, 7, u16::MAX]);
    assert_eq!(r.col::<u32>("all", "u32").unwrap(), [0, 7, u32::MAX]);
    assert_eq!(r.col::<u64>("all", "u64").unwrap(), [0, 7, u64::MAX]);
    assert_eq!(r.col::<i8>("all", "i8").unwrap(), [-1, 0, i8::MAX]);
    assert_eq!(r.col::<i16>("all", "i16").unwrap(), [-1, 0, i16::MAX]);
    assert_eq!(r.col::<i32>("all", "i32").unwrap(), [-1, 0, i32::MAX]);
    assert_eq!(r.col::<i64>("all", "i64").unwrap(), [-1, 0, i64::MAX]);
    let f = r.col::<f32>("all", "f32").unwrap();
    assert!(f[0] == 1.5 && f[1].is_nan() && f[2] == -3.25e-7);
    let d = r.col::<f64>("all", "f64").unwrap();
    assert!(d[0] == 1.0 / 3.0 && d[1].is_nan() && d[2] == -1e300);
    let t = r.table("all").unwrap();
    assert_eq!((t.rows(), t.section()), (3, Some("det/seg/c1")));
    assert_eq!(t.col("f32").unwrap().dp(), Some(2));
    assert_eq!(t.col("f64").unwrap().na(), "NA");
    assert_eq!(t.col("bool").unwrap().bools().unwrap(), [1, 255, 0]);
    let q = t.col("q16").unwrap().q16().unwrap();
    assert!((q.get(0) - 0.125).abs() < 1e-12 && q.get(1).is_nan() && (q.get(2) + 0.5).abs() < 1e-12);
    let pc = t.col("p").unwrap();
    assert!((pc.num(0) - 0.01).abs() < 1e-9 && pc.num(1).is_nan() && pc.num(2) < 1e-60);
    assert_eq!(t.col("utf8").unwrap().utf8().unwrap().to_strings(), ["a", "", "ä b"]);
    let sd = t.col("s").unwrap().dict().unwrap();
    assert_eq!(sd.to_strings(), ["x", "y", "x"]);
    assert_eq!(sd.dict.len(), 2);
    assert!(r.table("all#s").unwrap().is_dict());
    // missing integers: the sentinel (default the max, or the one set)
    assert!(t.col("u32").unwrap().num(2).is_nan() && t.col("i8").unwrap().num(2).is_nan());
    assert!(t.col("i64").unwrap().num(1).is_nan() && t.col("i64").unwrap().num(2) == i64::MAX as f64);
    assert!(t.col("bool").unwrap().num(1).is_nan());
    // wrong type
    assert!(r.col::<f64>("all", "f32").is_err() && r.col::<u32>("all", "s").is_err());
}

#[test]
fn matrix_csr_dict() {
    let p = tmp("nested.hvb");
    {
        let mut w = Writer::create(&p, Kind::Run, "test", "0").unwrap();
        w.dictionary("genes", Some("shared"), &["g0", "g1", "g2"]).unwrap();
        let big: Vec<String> = (0..300).map(|i| format!("d{i}")).collect();
        w.dictionary("big", None, &big).unwrap();
        let mut t = w.table("ev", Some("union/c1")).unwrap();
        t.matrix("ijc", &[1u32, 2, 3, 4, 5, 6], 3).unwrap();
        t.dict("gene", &[2, u32::MAX], "genes").unwrap();
        t.dict("wide", &[299, 0], "big").unwrap();
        t.csr("junctions", &[0, 3, 3], &[10u32, 11, 12]).unwrap();
        t.csr_strs("ids", &[0, 1, 3], &["a", "b", "a"]).unwrap();
        t.csr_dict("genes", &[0, 2, 2], &[0, 1], "genes").unwrap();
        assert!(t.csr("bad", &[0, 2, 1], &[1u8, 2]).is_err());
        assert!(t.matrix("bad2", &[1u8, 2, 3], 2).is_err());
        assert!(t.dict("bad3", &[3], "genes").is_err());
        w.finish().unwrap();
    }
    let r = Reader::open(&p).unwrap();
    aligned(&r);
    let t = r.table("ev").unwrap();
    assert_eq!(t.rows(), 2);
    let m = t.col("ijc").unwrap();
    assert_eq!((m.width(), m.values::<u32>().unwrap()), (3, &[1u32, 2, 3, 4, 5, 6][..]));
    let g = t.col("gene").unwrap().dict().unwrap();
    assert_eq!((g.get(0), g.get(1)), (Some("g2"), None));
    assert!(matches!(g.codes, Codes::U8(_)));
    let wd = t.col("wide").unwrap().dict().unwrap();
    assert!(matches!(wd.codes, Codes::U16(_)));
    assert_eq!(wd.get(0), Some("d299"));
    let (off, ch) = t.col("junctions").unwrap().csr().unwrap();
    assert_eq!((off, ch.values::<u32>().unwrap()), (&[0u32, 3, 3][..], &[10u32, 11, 12][..]));
    let (off, ch) = t.col("ids").unwrap().csr().unwrap();
    assert_eq!(off, [0, 1, 3]);
    assert_eq!(ch.dict().unwrap().to_strings(), ["a", "b", "a"]);
    let (_, ch) = t.col("genes").unwrap().csr().unwrap();
    assert_eq!(ch.strings().unwrap(), ["g0", "g1"]);
    // child columns are not table columns
    assert_eq!(t.columns().len(), 6);
}

#[test]
fn bins_texts_blocks() {
    let p = tmp("misc.hvb");
    {
        let mut w = Writer::create(&p, Kind::Report, "test", "0").unwrap();
        w.bin("state", Some("prep/x"), codec::REC, &[1, 2, 3, 4, 5]).unwrap();
        w.text("run.yml", None, "a: 1\n").unwrap();
        assert!(w.text("run.yml", None, "b").is_err());
        let root = w.block(1, None, vec![("title".into(), "Report".into())]).unwrap();
        let a = w.block(2, Some(root), vec![]).unwrap();
        w.block(3, Some(a), vec![("table".into(), "t".into()), ("n".into(), Value::U64(5))]).unwrap();
        w.block(4, Some(root), vec![("x".into(), Value::F64(1.5)), ("b".into(), Value::Bool(true)), ("i".into(), Value::I64(-2))]).unwrap();
        w.finish().unwrap();
    }
    let r = Reader::open(&p).unwrap();
    assert_eq!(r.kind(), Some(Kind::Report));
    assert_eq!(r.bin("state").unwrap(), (codec::REC, &[1u8, 2, 3, 4, 5][..]));
    assert_eq!(r.bin_section("state"), Some("prep/x"));
    assert_eq!(r.text("run.yml").unwrap(), "a: 1\n");
    let b = r.blocks();
    assert_eq!(b.len(), 4);
    // root, its two children contiguous, then the grandchild
    assert_eq!((b[0].ty, b[0].first_child, b[0].child_count), (1, 1, 2));
    assert_eq!((b[1].ty, b[2].ty, b[3].ty), (2, 4, 3));
    assert_eq!((b[1].first_child, b[1].child_count, b[3].parent), (3, 1, 1));
    assert_eq!(r.block_kvs(0), [("title", Value::Str("Report".into()))]);
    assert_eq!(r.block_kvs(2)[2], ("i", Value::I64(-2)));
    assert_eq!(r.block_kvs(3)[1], ("n", Value::U64(5)));
}

#[test]
fn section_copy_is_raw() {
    let (a, b) = (tmp("old.hvb"), tmp("new.hvb"));
    {
        let mut w = Writer::create(&a, Kind::Run, "test", "0").unwrap();
        w.dictionary("genes", Some("shared"), &["g0", "g1"]).unwrap();
        w.section("det/x/c1").fingerprint = 42;
        let mut t = w.table("det/x/c1/calls", Some("det/x/c1")).unwrap();
        t.col("v", &[1.0f64, 2.0]).unwrap().dp(1);
        t.dict("gene", &[1, 0], "genes").unwrap();
        t.csr_strs("ids", &[0, 2, 3], &["a", "b", "c"]).unwrap();
        w.bin("det/x/c1/state", Some("det/x/c1"), codec::RAW, b"abc").unwrap();
        w.text("det/x/c1/log", Some("det/x/c1"), "log").unwrap();
        let mut t = w.table("other", Some("det/y/c1")).unwrap();
        t.col("v", &[9u8]).unwrap();
        w.finish().unwrap();
    }
    let old = Reader::open(&a).unwrap();
    {
        let mut w = Writer::create(&b, Kind::Run, "test", "0").unwrap();
        w.text("pad", None, "x").unwrap();
        w.copy_section(&old, "det/x/c1").unwrap();
        w.finish().unwrap();
    }
    let r = Reader::open(&b).unwrap();
    aligned(&r);
    assert_eq!(r.section("det/x/c1").unwrap().fingerprint(), 42);
    assert!(!r.has_table("other") && r.has_table("genes"));
    let t = r.table("det/x/c1/calls").unwrap();
    assert_eq!(r.col::<f64>("det/x/c1/calls", "v").unwrap(), [1.0, 2.0]);
    assert_eq!(t.col("v").unwrap().dp(), Some(1));
    assert_eq!(t.col("gene").unwrap().strings().unwrap(), ["g1", "g0"]);
    assert_eq!(t.col("ids").unwrap().csr().unwrap().1.strings().unwrap(), ["a", "b", "c"]);
    assert_eq!(r.bin("det/x/c1/state").unwrap().1, b"abc");
    assert_eq!(r.text("det/x/c1/log").unwrap(), "log");
    // the blobs are the old bytes
    let (o, n) = (old.column("det/x/c1/calls", "v").unwrap().blob().unwrap(), t.col("v").unwrap().blob().unwrap());
    assert_eq!(o, n);
}

#[test]
fn unfinished_writer_leaves_no_file() {
    let p = tmp("unfinished.hvb");
    {
        let mut w = Writer::create(&p, Kind::Run, "test", "0").unwrap();
        w.table("t", None).unwrap().col("x", &[1u8]).unwrap();
    }
    let mut tmpf = p.clone().into_os_string();
    tmpf.push(".tmp");
    assert!(!p.exists() && !PathBuf::from(tmpf).exists());
}

#[test]
fn manifest_round_trip_and_checks() {
    let p = tmp("m.hvb");
    {
        let mut w = Writer::create(&p, Kind::Run, "test", "0").unwrap();
        w.section("s").set("k", "v");
        w.table("t", Some("s")).unwrap().strs("c", &["a"]).unwrap();
        w.finish().unwrap();
    }
    let r = Reader::open(&p).unwrap();
    let m = r.manifest();
    let b = encode_manifest(m);
    assert_eq!(&decode_manifest(&b).unwrap(), m);
    // a column whose link points outside is refused
    let mut bad = m.clone();
    bad.columns.iter_mut().find(|c| c.ty == ColType::Dict as u8).unwrap().link = 99;
    assert!(decode_manifest(&encode_manifest(&bad)).is_err());
    assert!(decode_manifest(&b[..b.len() - 1]).is_err());
    // from bytes (copied to alignment), and a damaged tail
    let bytes = std::fs::read(&p).unwrap();
    let r2 = Reader::from_bytes(&bytes[..]).unwrap();
    assert_eq!(r2.column("t", "c").unwrap().strings().unwrap(), ["a"]);
    let mut cut = bytes.clone();
    cut.truncate(bytes.len() - 1);
    assert!(Reader::from_bytes(&cut).is_err());
    assert!(Reader::from_bytes(b"HVB2....").is_err());
}

#[test]
fn picks_and_nlog10p() {
    assert_eq!(pick_int(&[0, 254]), ColType::U8);
    assert_eq!(pick_int(&[0, 255]), ColType::U16);
    assert_eq!(pick_int(&[-1, 5]), ColType::I32);
    assert_eq!(pick_int(&[0, 1 << 40]), ColType::I64);
    assert_eq!(pick_num(&[0.25, 0.5, f64::NAN]).ty, ColType::Q16);
    assert_eq!(pick_num(&[1.0 / 3.0]).ty, ColType::F64);
    assert_eq!(nlog10p_code(1.0), 0);
    assert_eq!(nlog10p_code(0.0), 65534);
    assert_eq!(nlog10p_code(f64::NAN), NLOG10P_NA);
    assert!((nlog10p_value(nlog10p_code(0.001)) - 0.001).abs() < 1e-12);
    assert_eq!(utc(0), "1970-01-01T00:00:00Z");
    let p = tmp("int.hvb");
    {
        let mut w = Writer::create(&p, Kind::Run, "test", "0").unwrap();
        let mut t = w.table("t", None).unwrap();
        t.int("a", &[1, 300]).unwrap();
        t.num("b", &[0.5, 1.25]).unwrap();
        t.fixed("c", &[0.5, 1.25], 3).unwrap();
        w.finish().unwrap();
    }
    let r = Reader::open(&p).unwrap();
    assert_eq!(r.col::<u16>("t", "a").unwrap(), [1, 300]);
    let c = r.column("t", "c").unwrap();
    assert_eq!((c.ty(), c.dp()), (ColType::Q16, Some(3)));
    assert_eq!(r.column("t", "b").unwrap().nums(), [0.5, 1.25]);
}

#[test]
fn live_view_outlives_writes_and_finish() {
    let p = tmp("live.hvb");
    let mut w = Writer::create(&p, Kind::Run, "t", "1").unwrap();
    let a: Vec<f32> = (0..100_000).map(|i| i as f32 * 0.5).collect();
    w.table("a", Some("s1")).unwrap().col("x", &a).unwrap();
    let r = std::sync::Arc::new(w.reader().unwrap());
    let x: Arr<f32> = arr_col(&r, "a", "x").unwrap();
    assert!(x.is_mapped());
    assert_eq!(&x[..], &a[..]);
    drop(a);
    // the writer goes on and finishes while the view is mapped
    let b: Vec<u32> = (0..50_000).collect();
    w.table("b", None).unwrap().csr_parts("y", ColType::U32, &[pod_bytes(&b[..10]), pod_bytes(&b[10..])]).unwrap();
    let r2 = std::sync::Arc::new(w.reader().unwrap());
    let (off, ch) = r2.column("b", "y").unwrap().csr().unwrap();
    assert_eq!((off, ch.values::<u32>().unwrap().len()), (&[0u32, 10, 50_000][..], 50_000));
    w.finish().unwrap();
    assert_eq!(x[99_999], 49_999.5);
    let r3 = Reader::open(&p).unwrap();
    assert_eq!(r3.col::<f32>("a", "x").unwrap()[7], 3.5);
    drop((x, r, r2, r3));
    let _ = std::fs::remove_file(&p);
}

fn pod_bytes<T: Pod>(v: &[T]) -> &[u8] {
    // SAFETY: plain values viewed as their bytes
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), std::mem::size_of_val(v)) }
}

mod rec_io {
    use crate::{rec, Arr, Kind, Reader, Writer};
    use he_rec::table::{Columns, Format, Writer as TW};
    use he_rec::{Bin, Fix, List, Na, Num, Nums, Rec, B01};
    use std::sync::Arc;

    #[derive(Rec, Default, Clone)]
    struct Row {
        gene: String,
        #[rec("p.adjust")]
        p: Num,
        dpsi: Fix<4>,
        sym: Na<String>,
        juncs: List<String>,
        n: u32,
        delta: i64,
        flag: B01,
        depth: Na<Nums>,
        strand: char,
        x: f64,
    }

    #[derive(Bin, Debug, PartialEq)]
    struct State {
        name: String,
        cov: Vec<Arr<f64>>,
        arc: Arr<u32>,
        tail: u8,
    }

    #[test]
    fn tables_render_as_their_text_and_states_map() {
        let rows = vec![
            Row { gene: "g1".into(), p: Num(0.0123456789), dpsi: Fix(-0.25), sym: Na(Some("A,b".into())), juncs: List(vec!["1-2".into(), "3-4".into()]), n: 300, delta: -70000, flag: B01(true), depth: Na(Some(Nums(vec![1.5, 2.0]))), strand: '+', x: 1e-7 },
            Row { gene: "g2".into(), sym: Na(None), juncs: List(vec![]), delta: 5, depth: Na(None), strand: '-', x: 2.0, ..Row::default() },
            Row { gene: "g1".into(), sym: Na(Some("C".into())), strand: '+', ..Row::default() },
        ];
        let text = String::from_utf8(he_rec::table::write_all(Vec::new(), Format::Csv, &rows).unwrap()).unwrap();
        let mut tw = TW::to::<Row>(Columns, &["s1".into()]).unwrap();
        for r in &rows {
            tw.row_with(r, &[7u8]).unwrap();
        }
        let cols = tw.into_inner().unwrap();
        let state = State { name: "s".into(), cov: vec![Arr::from(vec![1.0, 2.5]), Arr::from(vec![])], arc: Arr::from(vec![3, 4, 5]), tail: 9 };

        let path = std::env::temp_dir().join(format!("he_hvb_rec_{}.hvb", std::process::id()));
        let mut w = Writer::create(&path, Kind::Run, "t", "1").unwrap();
        rec::put_table(&mut w, "rows", Some("sec"), &cols).unwrap();
        rec::put_record(&mut w, "state", Some("sec"), &state).unwrap();
        w.finish().unwrap();
        let r = Arc::new(Reader::open(&path).unwrap());

        let mut t = he_rec::table::Writer::new::<Row>(Vec::new(), Format::Csv, &["s1".into()]).unwrap();
        for x in &rows {
            t.row_with(x, &[7u8]).unwrap();
        }
        let want = String::from_utf8(t.into_inner().unwrap()).unwrap();
        assert_eq!(String::from_utf8(rec::render(&r, "rows", Format::Csv, None).unwrap()).unwrap(), want);
        assert!(want.starts_with(&text.lines().next().unwrap().to_string()));
        assert_eq!(String::from_utf8(rec::render(&r, "rows", Format::Tsv, Some(&[2])).unwrap()).unwrap().lines().nth(1).unwrap(), "g1\tNA\tNA\tC\tNA\t0\t0\t0\tNA\t+\t0\t7");
        // narrowed integers, dictionary strings
        let tb = r.table("rows").unwrap();
        assert_eq!((tb.col("n").unwrap().ty(), tb.col("delta").unwrap().ty(), tb.col("sym").unwrap().ty()), (crate::ColType::U16, crate::ColType::I32, crate::ColType::Dict));
        assert_eq!(tb.col("dpsi").unwrap().fmt_tag(), "fix:4");

        let back: State = rec::record(&r, "state").unwrap();
        assert_eq!(back, state);
        assert!(back.arc.is_mapped() && back.cov[0].is_mapped());
        drop(back);
        drop(r);
        let _ = std::fs::remove_file(&path);
    }
}

mod columns_io {
    use crate::{rec, Arr, Kind, Reader, Writer};
    use he_rec::table::{columns_text, Format};
    use he_rec::{Na, Rec};
    use std::sync::Arc;

    #[derive(Rec)]
    #[rec(columns)]
    struct T {
        name: Vec<String>,
        #[rec(fmt = "num")]
        x: Arr<f64>,
        n: Vec<u32>,
        sym: Vec<Na<String>>,
    }

    #[test]
    fn columns_render_as_their_text() {
        let t = T { name: vec!["a".into(), "b".into(), "a".into()], x: Arr::from(vec![0.123456789, f64::NAN, 2.0]), n: vec![1, 2, 3], sym: vec![Na(None), Na(Some("S".into())), Na(None)] };
        let path = std::env::temp_dir().join(format!("he_hvb_cols_{}.hvb", std::process::id()));
        let mut w = Writer::create(&path, Kind::Run, "t", "1").unwrap();
        rec::put_columns(&mut w, "t", None, &t).unwrap();
        w.finish().unwrap();
        let r = Arc::new(Reader::open(&path).unwrap());
        assert_eq!(rec::render(&r, "t", Format::Csv, None).unwrap(), columns_text(Vec::new(), Format::Csv, &t).unwrap());
        drop(r);
        let _ = std::fs::remove_file(&path);
    }
}

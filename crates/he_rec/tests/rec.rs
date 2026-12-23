use he_rec::table::{header, read_all, to_line, write_all, Format, Layout, Writer};
use he_rec::{from_bin, to_bin, Bin, Fix, Ints, List, Na, Num, Nums, PyBool, Rec, Sci, B01};
use std::collections::{BTreeMap, HashMap};

#[derive(Rec, Debug, PartialEq, Default, Clone, Copy)]
enum Strand {
    #[default]
    #[rec("+")]
    Plus,
    #[rec("-")]
    Minus,
    Unknown,
}

#[derive(Rec, Debug, PartialEq, Default, Clone)]
struct Row {
    gene_id: String,
    #[rec("p.adjust")]
    padj: Num,
    dpsi: Fix<4>,
    symbol: Na<String>,
    juncs: List<String>,
    novel: B01,
    n: u32,
}

fn rows() -> Vec<Row> {
    vec![
        Row { gene_id: "g1".into(), padj: Num(0.0123456789), dpsi: Fix(-0.25), symbol: Na(Some("A,b".into())), juncs: List(vec!["1-2".into(), "3-4".into()]), novel: B01(true), n: 3 },
        Row { gene_id: "g2".into(), padj: Num(f64::NAN), dpsi: Fix(f64::NAN), symbol: Na(None), juncs: List(vec![]), novel: B01(false), n: 0 },
    ]
}

#[test]
fn struct_csv_struct() {
    assert_eq!(header::<Row>(), ["gene_id", "p.adjust", "dpsi", "symbol", "juncs", "novel", "n"]);
    let b = write_all(Vec::new(), Format::Csv, &rows()).unwrap();
    let s = String::from_utf8(b.clone()).unwrap();
    assert_eq!(s, "gene_id,p.adjust,dpsi,symbol,juncs,novel,n\ng1,0.0123457,-0.2500,\"A,b\",1-2;3-4,1,3\ng2,NA,NA,NA,NA,0,0\n");
    let back: Vec<Row> = read_all(&b[..], Format::Csv).unwrap();
    assert_eq!(back[0].gene_id, "g1");
    assert_eq!(back[0].symbol.as_deref(), Some("A,b"));
    assert_eq!(back[0].juncs.0.len(), 2);
    assert!(back[1].padj.0.is_nan() && back[1].symbol.is_none() && !back[1].novel.0);
    // the program's field rule (a global switch: tested here, not in a test of its own running in parallel)
    he_rec::table::semicolon_fields(true);
    let b = write_all(Vec::new(), Format::Csv, &rows()[..1]).unwrap();
    he_rec::table::semicolon_fields(false);
    assert_eq!(String::from_utf8(b).unwrap().lines().nth(1).unwrap(), "g1,0.0123457,-0.2500,A;b,1-2;3-4,1,3");
}

#[test]
fn extra_columns_and_tsv() {
    let mut t = Writer::new::<Row>(Vec::new(), Format::Tsv, &["s1".into(), "s2".into()]).unwrap();
    t.row_with(&rows()[1], &[Num(1.5), Num(2.0)]).unwrap();
    let s = String::from_utf8(t.into_inner().unwrap()).unwrap();
    assert_eq!(s, "gene_id\tp.adjust\tdpsi\tsymbol\tjuncs\tnovel\tn\ts1\ts2\ng2\tNA\tNA\tNA\tNA\t0\t0\t1.5\t2\n");
}

#[test]
fn read_ignores_order_and_extra_columns() {
    #[derive(Rec, Default)]
    struct Few {
        n: u32,
        gene_id: String,
        absent: Num,
    }
    let b = write_all(Vec::new(), Format::Csv, &rows()).unwrap();
    let v: Vec<Few> = read_all(&b[..], Format::Csv).unwrap();
    assert_eq!((v[0].n, v[0].gene_id.as_str()), (3, "g1"));
    assert!(v[0].absent.0.is_nan());
    let lay = Layout::<Few>::of(["gene_id", "x"]);
    assert_eq!(lay.missing(), ["n", "absent"]);
}

#[derive(Rec, Debug, Default, PartialEq)]
struct Grp {
    m_detected: u8,
    m_p: Num,
}

#[derive(Rec, Debug, Default, PartialEq)]
struct Nested {
    id: String,
    rmats: Grp,
    tail: String,
}

#[test]
fn nested_groups() {
    assert_eq!(header::<Nested>(), ["id", "m_detected", "m_p", "tail"]);
    let b = write_all(Vec::new(), Format::Csv, &[Nested { id: "a".into(), rmats: Grp { m_detected: 1, m_p: Num(0.5) }, tail: "t".into() }, Nested::default()]).unwrap();
    assert_eq!(String::from_utf8(b.clone()).unwrap(), "id,m_detected,m_p,tail\na,1,0.5,t\n,0,NA,\n");
    let back: Vec<Nested> = read_all(&b[..], Format::Csv).unwrap();
    assert_eq!(back[0].rmats, Grp { m_detected: 1, m_p: Num(0.5) });
    assert_eq!(back[1].tail, "");
}

#[test]
fn wrong_width_fails() {
    let mut t = Writer::new::<Row>(Vec::new(), Format::Csv, &[]).unwrap();
    t.row(&rows()[0]).unwrap();
    assert!(t.row_with(&rows()[0], &[1]).is_err());
}

#[test]
fn rows_by_shape() {
    // tuples of records, slices, arrays and nested Vecs are flattened in order
    let g = Grp { m_detected: 2, m_p: Num(1e-9) };
    let line = to_line(Format::Csv, &(&"x".to_string(), &g, [1i64, 2], vec![(Fix::<3>(0.5), 'c')], &[7u32][..])).unwrap();
    assert_eq!(String::from_utf8(line).unwrap(), "x,2,1e-09,1,2,0.500,c,7\n");
    let mut t = Writer::rows(Vec::new(), Format::Space);
    t.row_by(|r| {
        r.cell("a").cell(&1.0f64).cols(&g);
    })
    .unwrap();
    assert_eq!(String::from_utf8(t.into_inner().unwrap()).unwrap(), "a 1 2 1e-09\n");
}

#[derive(Rec, Debug, Default, PartialEq)]
struct Cells {
    s: Strand,
    o: Option<i64>,
    f: f64,
    g: f32,
    b: bool,
    pb: PyBool,
    sci: Sci<3>,
    ns: Nums,
    is: Ints,
    lf: List<Fix<2>>,
    nn: Na<Nums>,
    ni: Na<usize>,
    c: char,
    hex: u32,
    #[rec(skip)]
    cache: Vec<u8>,
}

#[test]
fn every_cell_round_trips() {
    let v = Cells {
        s: Strand::Minus,
        o: Some(-4),
        f: 1e20,
        g: 0.1,
        b: true,
        pb: PyBool(true),
        sci: Sci(1.23456e-7),
        ns: Nums(vec![1.0, 0.333333333, f64::NAN]),
        is: Ints(vec![1, 22, 3]),
        lf: List(vec![Fix(1.0), Fix(2.345)]),
        nn: Na(Some(Nums(vec![2.5]))),
        ni: Na(None),
        c: '+',
        hex: 255,
        cache: vec![9],
    };
    assert_eq!(header::<Cells>(), ["s", "o", "f", "g", "b", "pb", "sci", "ns", "is", "lf", "nn", "ni", "c", "hex"]);
    let b = write_all(Vec::new(), Format::Tsv, std::slice::from_ref(&v)).unwrap();
    let s = String::from_utf8(b.clone()).unwrap();
    assert_eq!(s.lines().nth(1).unwrap(), "-\t-4\t1e20\t0.1\ttrue\tTrue\t1.235e-7\t1,0.333333,NA\t1,22,3\t1.00;2.35\t2.5\tNA\t+\t255");
    let back: Vec<Cells> = read_all(&b[..], Format::Tsv).unwrap();
    let w = &back[0];
    assert_eq!((w.s, w.o, w.f, w.g, w.b, w.pb, w.c, w.hex), (Strand::Minus, Some(-4), 1e20, 0.1, true, PyBool(true), '+', 255));
    assert_eq!((w.is.clone(), w.ni), (Ints(vec![1, 22, 3]), Na(None)));
    assert!(w.cache.is_empty());
    // the other spellings read back
    let t = "s\to\thex\tb\nUnknown\t\t0xff\tfalse\n";
    let back: Vec<Cells> = read_all(t.as_bytes(), Format::Tsv).unwrap();
    assert_eq!((back[0].s, back[0].o, back[0].hex, back[0].b), (Strand::Unknown, None, 255, false));
    // errors name the line and column
    let e = read_all::<Cells, _>("s\thex\n+\tzz\n".as_bytes(), Format::Tsv).unwrap_err().to_string();
    assert!(e.contains("line 2") && e.contains("column hex"), "{e}");
    assert!(read_all::<Cells, _>("s\n*\n".as_bytes(), Format::Tsv).is_err());
}

#[test]
fn plain_floats_shortest() {
    let line = |x: f64| String::from_utf8(to_line(Format::Csv, &x).unwrap()).unwrap();
    assert_eq!(line(1.0), "1\n");
    assert_eq!(line(-0.0), "0\n");
    assert_eq!(line(1e-7), "1e-7\n");
    assert_eq!(line(2.5e20), "2.5e20\n");
    assert_eq!(line(123456.75), "123456.75\n");
    assert_eq!(line(f64::NAN), "NaN\n");
    assert_eq!(line(f64::NEG_INFINITY), "-inf\n");
}

// ------------------------------------------------------------------------------------------------ binary

#[derive(Bin, Debug, Default, PartialEq, Clone)]
struct Csr<T> {
    off: Vec<u32>,
    v: Vec<T>,
}

#[derive(Bin, Debug, Default, PartialEq)]
struct Cache {
    name: String,
    rows: Csr<(i64, i64, u8)>,
    by: HashMap<String, Vec<f64>>,
    order: BTreeMap<u32, Option<Strand>>,
    arr: [u16; 3],
    cells: (Num, Na<String>, B01),
    boxed: Box<str>,
    flag: bool,
    n: usize,
    #[rec(skip)]
    scratch: Vec<u8>,
}

#[derive(Bin)]
struct CacheRef<'a> {
    name: &'a str,
    rows: &'a Csr<(i64, i64, u8)>,
    by: HashMap<String, Vec<f64>>,
}

#[test]
fn binary_round_trips() {
    let c = Cache {
        name: "x".into(),
        rows: Csr { off: vec![0, 2], v: vec![(1, 2, 3), (-4, 5, 6)] },
        by: [("a".to_string(), vec![1.5, -2.0])].into_iter().collect(),
        order: [(3, Some(Strand::Minus)), (1, None)].into_iter().collect(),
        arr: [1, 2, 3],
        cells: (Num(0.5), Na(Some("q".into())), B01(true)),
        boxed: "bx".into(),
        flag: true,
        n: 7,
        scratch: vec![1],
    };
    let b = to_bin(&c);
    let back: Cache = from_bin(&b).unwrap();
    assert_eq!(back, Cache { scratch: vec![], ..c });
    // a borrowed record writes the same bytes as its owned prefix
    let r = CacheRef { name: "x", rows: &back.rows, by: back.by.clone() };
    let rb = to_bin(&r);
    assert_eq!(&b[..rb.len()], &rb[..]);
    assert!(from_bin::<Cache>(&b[..b.len() - 1]).is_err());
    assert!(from_bin::<u8>(&[1, 2]).is_err());
}

// ------------------------------------------------------------------------------------------------ columns

/// the CSV text of a table made from its columns (as an export does)
fn rendered(cols: &[he_rec::Column], fmt: Format) -> String {
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    let mut w = Writer::with_names(Vec::new(), fmt, &names).unwrap();
    let n = cols.first().map_or(0, |c| c.data.rows());
    let mut cell = Vec::new();
    for i in 0..n {
        let texts: Vec<String> = cols
            .iter()
            .map(|c| {
                cell.clear();
                he_rec::render(&c.fmt, &c.data.val(i), &mut cell);
                String::from_utf8(cell.clone()).unwrap()
            })
            .collect();
        w.row(&texts).unwrap();
    }
    String::from_utf8(w.into_inner().unwrap()).unwrap()
}

#[test]
fn columns_render_as_the_text() {
    use he_rec::table::Columns;
    let cells = Cells {
        s: Strand::Minus,
        o: None,
        f: 1e20,
        g: 0.1,
        b: true,
        pb: PyBool(false),
        sci: Sci(1.23456e-7),
        ns: Nums(vec![1.0, 0.333333333, f64::NAN]),
        is: Ints(vec![]),
        lf: List(vec![Fix(1.0), Fix(2.345)]),
        nn: Na(None),
        ni: Na(Some(7)),
        c: '+',
        hex: 255,
        cache: vec![],
    };
    let other = Cells { o: Some(-4), nn: Na(Some(Nums(vec![2.5]))), lf: List(vec![]), ns: Nums(vec![]), ..Cells::default() };
    let rows = [cells, other];
    let text = String::from_utf8(write_all(Vec::new(), Format::Tsv, &rows).unwrap()).unwrap();
    let mut w = Writer::to::<Cells>(Columns, &[]).unwrap();
    for r in &rows {
        w.row(r).unwrap();
    }
    let cols = w.into_inner().unwrap();
    assert_eq!(cols.iter().map(|c| c.fmt.to_string()).collect::<Vec<_>>(), [
        "str", "opt:int", "f64", "f32", "bool", "pybool", "sci:3", "nums", "ints", "list:fix:2", "na:nums", "na:int", "str", "int"
    ]);
    assert_eq!(rendered(&cols, Format::Tsv), text);
    // the tag reads back
    for c in &cols {
        assert_eq!(c.fmt.to_string().parse::<he_rec::Fmt>().unwrap(), c.fmt);
    }

    // records with extra columns, the CSV field rule
    let mut w = Writer::to::<Row>(Columns, &["s1".into()]).unwrap();
    for r in rows_() {
        w.row_with(&r, &[Num(0.5)]).unwrap();
    }
    let cols = w.into_inner().unwrap();
    let mut t = Writer::new::<Row>(Vec::new(), Format::Csv, &["s1".into()]).unwrap();
    for r in rows_() {
        t.row_with(&r, &[Num(0.5)]).unwrap();
    }
    assert_eq!(rendered(&cols, Format::Csv), String::from_utf8(t.into_inner().unwrap()).unwrap());

    // a table of no rows keeps its formats; a row of another width fails
    let cols = Writer::to::<Grp>(Columns, &[]).unwrap().into_inner().unwrap();
    assert_eq!((cols.len(), cols[1].fmt.clone(), cols[1].data.rows()), (2, he_rec::Fmt::Num, 0));
    let mut w = Writer::to_names(Columns, &["a", "b"]).unwrap();
    w.row(&(1, 2)).unwrap();
    assert!(w.row(&(1, 2, 3)).is_err());
}

fn rows_() -> Vec<Row> {
    rows()
}

#[test]
fn columns_append_in_parts() {
    use he_rec::ColData;
    let mut a = ColData::default();
    a.missing();
    a.str("x");
    let mut b = ColData::default();
    b.str("y");
    b.str("x");
    b.missing();
    a.append(b);
    let v: Vec<_> = (0..a.rows()).map(|i| a.val(i)).collect();
    use he_rec::Val::*;
    assert_eq!(v, [Na, Str("x"), Str("y"), Str("x"), Na]);
    let mut l = ColData::default();
    l.list(|k| k.i64(1));
    let mut m = ColData::default();
    m.missing();
    m.list(|k| {
        k.i64(2);
        k.i64(3)
    });
    l.append(m);
    assert_eq!((0..l.rows()).map(|i| l.val(i)).collect::<Vec<_>>(), [List(vec![I64(1)]), List(vec![]), List(vec![I64(2), I64(3)])]);
}

mod columns {
    use he_rec::table::{columns_text, write_all, Format};
    use he_rec::{from_bin, to_bin, Fix, Na, Rec};

    #[derive(Rec, Debug, PartialEq, Clone, Copy, Default)]
    enum Side {
        #[default]
        Left,
        Right,
    }

    #[derive(Rec, Default)]
    struct Row {
        gene: String,
        #[rec("p.adj")]
        p: f64,
        dpsi: Fix<4>,
        n: u32,
        strand: char,
        side: Side,
        sym: Na<String>,
        ok: bool,
    }

    #[derive(Rec, Debug, PartialEq)]
    #[rec(columns)]
    struct Table {
        gene: Vec<String>,
        #[rec("p.adj")]
        p: Vec<f64>,
        #[rec(fmt = "fix:4")]
        dpsi: Vec<f64>,
        n: Box<[u32]>,
        strand: Vec<char>,
        side: Vec<Side>,
        sym: Vec<Na<String>>,
        ok: Vec<bool>,
        #[rec(skip)]
        scratch: Vec<u8>,
    }

    #[test]
    fn a_table_of_columns_writes_the_rows_text() {
        let t = Table {
            gene: vec!["g1".into(), "g,2".into()],
            p: vec![0.25, 1e-7],
            dpsi: vec![-0.123456, f64::NAN],
            n: vec![3, 70000].into(),
            strand: vec!['+', '-'],
            side: vec![Side::Left, Side::Right],
            sym: vec![Na(Some("A".into())), Na(None)],
            ok: vec![true, false],
            scratch: vec![1, 2, 3],
        };
        let rows: Vec<Row> = (0..2)
            .map(|i| Row { gene: t.gene[i].clone(), p: t.p[i], dpsi: Fix(t.dpsi[i]), n: t.n[i], strand: t.strand[i], side: t.side[i], sym: t.sym[i].clone(), ok: t.ok[i] })
            .collect();
        for f in [Format::Csv, Format::Tsv] {
            assert_eq!(columns_text(Vec::new(), f, &t).unwrap(), write_all(Vec::new(), f, &rows).unwrap());
        }
        let back: Table = from_bin(&to_bin(&t)).unwrap();
        assert!(back.scratch.is_empty());
        assert_eq!(to_bin(&back), to_bin(&t));
    }
}

//! Same results as the `csv` crate on tricky inputs and rows.

fn ours(input: &[u8], delim: u8, quoting: bool, headers: bool) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    let mut rd = crate::ReaderBuilder::new().delimiter(delim).quoting(quoting).flexible(true).has_headers(headers).from_reader(input);
    let h = rd.headers().map_err(|e| e.to_string())?.iter().map(String::from).collect();
    let mut rows = Vec::new();
    for r in rd.records() {
        let r = r.map_err(|e| e.to_string())?;
        rows.push(r.iter().map(String::from).collect());
    }
    Ok((h, rows))
}

fn theirs(input: &[u8], delim: u8, quoting: bool, headers: bool) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    let mut rd = csv::ReaderBuilder::new().delimiter(delim).quoting(quoting).flexible(true).has_headers(headers).from_reader(input);
    let h = rd.headers().map_err(|e| e.to_string())?.iter().map(String::from).collect();
    let mut rows = Vec::new();
    for r in rd.records() {
        let r = r.map_err(|e| e.to_string())?;
        rows.push(r.iter().map(String::from).collect());
    }
    Ok((h, rows))
}

#[test]
fn read_like_csv() {
    let cases: &[&str] = &[
        "",
        "a",
        "a,b\n1,2\n",
        "a,b\r\n1,2\r\n3,4",
        "a,b\r1,2\r",
        "\u{feff}x,y\n1,2\n",
        "\n\na,b\n\n1,2\n\n\n3,4\n",
        "a,b\n\"x,1\",\"he said \"\"hi\"\"\"\n",
        "a,b\n\"multi\nline\",2\n3,4\n",
        "a,b\n\"ab\"c,d\n",
        "a,b\nx\"y,z\n",
        "a,b\n,\n,,\n",
        "a,b\n\"\"\n",
        "a,b\n\"open quote,1\n2,3",
        "a,b\n1,2,3\n4\n",
        "a,,b\n é,\"ü\",ß\n",
        "\"h1\",h2\n1,2",
    ];
    for c in cases {
        for headers in [true, false] {
            for (d, q) in [(b',', true), (b'\t', false), (b' ', false), (b',', false)] {
                let input = if d == b',' { c.to_string() } else { c.replace(',', &(d as char).to_string()) };
                let a = ours(input.as_bytes(), d, q, headers);
                let b = theirs(input.as_bytes(), d, q, headers);
                assert_eq!(a.as_ref().ok(), b.as_ref().ok(), "input {input:?} delim {d} quoting {q} headers {headers}");
            }
        }
    }
}

#[test]
fn widths_checked_unless_flexible() {
    let mut rd = crate::Reader::from_reader(&b"a,b\n1,2\n3\n"[..]);
    let got: Vec<_> = rd.records().collect();
    assert!(got[0].is_ok());
    assert!(got[1].as_ref().unwrap_err().to_string().contains("line 3"));
    let mut rd = csv::Reader::from_reader(&b"a,b\n1,2\n3\n"[..]);
    assert!(rd.records().nth(1).unwrap().is_err());
}

#[test]
fn bad_utf8_and_split_chars() {
    // a 2-byte char cut by the delimiter: the whole record is UTF-8 but neither field is
    let mut rd = crate::ReaderBuilder::new().has_headers(false).from_reader(&b"\xC3,\xA9\n"[..]);
    assert!(rd.records().next().unwrap().is_err());
    let mut rd = crate::ReaderBuilder::new().has_headers(false).from_reader(&b"ok,\xFF\n"[..]);
    let mut r = crate::ByteRecord::new();
    assert!(rd.read_byte_record(&mut r).unwrap());
    assert_eq!(r.get(1), Some(&b"\xFF"[..]));
}

fn write_ours(rows: &[Vec<&str>], d: u8, style: crate::QuoteStyle) -> Vec<u8> {
    let mut w = crate::WriterBuilder::new().delimiter(d).quote_style(style).flexible(true).from_writer(Vec::new());
    for r in rows {
        w.write_record(r).unwrap();
    }
    w.into_inner().unwrap()
}

fn write_theirs(rows: &[Vec<&str>], d: u8, style: csv::QuoteStyle) -> Vec<u8> {
    let mut w = csv::WriterBuilder::new().delimiter(d).quote_style(style).flexible(true).from_writer(Vec::new());
    for r in rows {
        w.write_record(r).unwrap();
    }
    w.into_inner().unwrap()
}

#[test]
fn write_like_csv() {
    let rows: Vec<Vec<&str>> = vec![
        vec!["a", "b,c", "d\"e", "f\ng", "h\ri", ""],
        vec![""],
        vec![],
        vec!["", ""],
        vec!["x y", "tab\there", "é"],
        vec!["\"", "\"\"", " "],
    ];
    for d in [b',', b'\t', b' '] {
        for (a, b) in [(crate::QuoteStyle::Necessary, csv::QuoteStyle::Necessary), (crate::QuoteStyle::Never, csv::QuoteStyle::Never), (crate::QuoteStyle::Always, csv::QuoteStyle::Always)] {
            assert_eq!(String::from_utf8(write_ours(&rows, d, a)).unwrap(), String::from_utf8(write_theirs(&rows, d, b)).unwrap(), "delim {d} {a:?}");
        }
    }
    // fixed width unless flexible
    let mut w = crate::Writer::from_writer(Vec::new());
    w.write_record(["a", "b"]).unwrap();
    assert!(w.write_record(["a"]).is_err());
}

#[test]
fn records_api() {
    let mut r: crate::StringRecord = ["a", " b ", "c"].iter().collect();
    assert_eq!((&r[1], r.len(), r.get(3)), (" b ", 3, None));
    r.trim();
    assert_eq!(r.iter().rev().collect::<Vec<_>>(), ["c", "b", "a"]);
    r.truncate(1);
    r.push_field("z");
    assert_eq!(format!("{r:?}"), "StringRecord([\"a\", \"z\"])");
    assert_eq!(r.as_slice(), "az");
    // headers() without headers is still the first data record
    let mut rd = crate::ReaderBuilder::new().has_headers(false).from_reader(&b"1,2\n3,4\n"[..]);
    assert_eq!(rd.headers().unwrap().get(0), Some("1"));
    assert_eq!(rd.records().count(), 2);
}

#[test]
fn position_like_csv() {
    for text in ["#c\ta\nh1\th2\n1\t2\n", "\u{feff}h1\th2\r\n1\t2\r\n", "\n\nh\n\"q\nq\"\nx\n"] {
        let mut a = crate::ReaderBuilder::new().delimiter(b'\t').flexible(true).has_headers(false).from_reader(text.as_bytes());
        let mut b = csv::ReaderBuilder::new().delimiter(b'\t').flexible(true).has_headers(false).from_reader(text.as_bytes());
        let (mut ra, mut rb) = (crate::StringRecord::new(), csv::StringRecord::new());
        loop {
            let (ga, gb) = (a.read_record(&mut ra).unwrap(), b.read_record(&mut rb).unwrap());
            assert_eq!(ga, gb);
            if !ga {
                break;
            }
            assert_eq!(a.position().byte(), b.position().byte(), "{text:?} after {ra:?}");
        }
    }
}

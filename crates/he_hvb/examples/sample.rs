//! Writes a small run bundle with every column type, for the readers of other languages:
//! `cargo run --profile quick -p he_hvb --example sample -- OUT.hvb`
use he_hvb::{codec, Kind, Writer};

fn main() -> he_hvb::Result<()> {
    let out = std::env::args().nth(1).unwrap_or_else(|| "sample.hvb".into());
    let mut w = Writer::create(&out, Kind::Run, "he_hvb-sample", env!("CARGO_PKG_VERSION"))?;
    w.meta("title", "he_hvb sample");
    w.section("shared").fingerprint = 1;
    let s = w.section("det/seg/c1");
    s.fingerprint = 2;
    s.inputs = "detector=seg\ncontrast=c1\n".into();

    let mut t = w.table("samples", Some("shared"))?;
    t.strs("sample", &["s1", "s2", "s3", "s4"])?;
    t.strs("group", &["ctrl", "ctrl", "case", "case"])?;
    t.col("reads", &[1_000_000u32, 2_000_000, 1_500_000, 900_000])?;
    t.bool("paired", &[true, true, false, true])?;

    let n: i32 = 1000;
    let genes: Vec<String> = (0..300).map(|i| format!("G{i}")).collect();
    w.dictionary("genes", Some("shared"), &genes)?;
    let gene: Vec<u32> = (0..n).map(|i| if i % 50 == 0 { u32::MAX } else { (i % 300) as u32 }).collect();
    let dpsi: Vec<f64> = (0..n).map(|i| if i % 97 == 0 { f64::NAN } else { ((i * 37 % 2001) as f64 - 1000.0) / 1000.0 }).collect();
    let p: Vec<f64> = (0..n).map(|i| if i % 89 == 0 { f64::NAN } else { ((i + 1) as f64 / n as f64).powi(3) }).collect();
    let score: Vec<f32> = (0..n).map(|i| (i as f32).sqrt()).collect();
    let start: Vec<i32> = (0..n).map(|i| 10_000 + i * 150 - 50_000).collect();
    let counts: Vec<u32> = (0..n * 4).map(|i| (i * 7 % 600) as u32).collect();
    let hit: Vec<Option<bool>> = (0..n).map(|i| if i % 5 == 0 { None } else { Some(i % 2 == 0) }).collect();
    let off: Vec<u32> = (0..=n as u32).map(|i| i * 2).collect();
    let jx: Vec<u32> = (0..2 * n as u32).collect();
    let mut t = w.table("fused", Some("det/seg/c1"))?;
    t.dict("gene", &gene, "genes")?;
    t.q16("dpsi", &dpsi, 0.001)?.na("NA");
    t.nlog10p("lfdr", &p)?;
    t.col("score", &score)?.dp(2);
    t.col("start", &start)?;
    t.matrix("counts", &counts, 4)?;
    t.bool_opt("hit", &hit)?;
    t.csr("junctions", &off, &jx)?;
    w.bin("det/seg/c1/nullhist", Some("det/seg/c1"), codec::RAW, &[3, 1, 4, 1, 5])?;
    w.text("run.yml", None, "samples: samples.csv\ncontrasts: [c1]\n")?;
    w.finish()?;
    println!("{out}");
    Ok(())
}

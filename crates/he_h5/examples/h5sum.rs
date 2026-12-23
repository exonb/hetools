//! Summary of a 10x .h5 matrix or of the counts of an .h5ad: barcodes, features, entries, total counts, the counts of the first barcodes and the first
//! feature ids (to compare with another reader). With OUT.h5, also written as a 10x matrix.
//! `cargo run --example h5sum -- FILE.h5|FILE.h5ad [OUT.h5]`
fn main() -> anyhow::Result<()> {
    let p = std::env::args().nth(1).ok_or_else(|| anyhow::anyhow!("usage: h5sum FILE.h5|FILE.h5ad [OUT.h5]"))?;
    let t = std::time::Instant::now();
    let path = std::path::Path::new(&p);
    let m = if p.ends_with(".h5ad") { he_h5::h5ad::read(path)? } else { he_h5::tenx::read(path)? };
    let tot: f64 = m.data.iter().sum();
    println!("barcodes {} features {} entries {} total {}", m.barcodes.len(), m.feature_id.len(), m.data.len(), tot);
    for b in 0..3.min(m.barcodes.len()) {
        println!("{} {}", m.barcodes[b], m.column(b).map(|x| x.1).sum::<f64>());
    }
    println!("features {:?} {:?} last {:?}", &m.feature_id[..3], &m.feature_name[..3], m.feature_id.last());
    println!("types {:?}", m.feature_type.iter().collect::<std::collections::BTreeSet<_>>());
    println!("read in {:.2}s", t.elapsed().as_secs_f64());
    if let Some(o) = std::env::args().nth(2) {
        let t = std::time::Instant::now();
        he_h5::tenx::write(std::path::Path::new(&o), &m, "genome")?;
        println!("written in {:.2}s", t.elapsed().as_secs_f64());
    }
    Ok(())
}

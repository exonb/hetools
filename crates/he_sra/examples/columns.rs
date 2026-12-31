//! Physical columns of a run: `columns RUN.sra`
fn main() -> anyhow::Result<()> {
    for l in he_sra::columns(std::path::Path::new(&std::env::args().nth(1).expect("RUN.sra")))? {
        println!("{l}");
    }
    Ok(())
}

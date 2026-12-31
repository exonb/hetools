//! Examples printed in the standards are not part of this repository. Whoever has them beside it (`hetools_check/vectors`) runs the
//! tests with them; elsewhere those tests say so and do nothing.
use std::collections::HashMap;

pub fn kept(file: &str) -> Option<String> {
    // beside the repository, however deep the crate lies in it
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|d| d.join("hetools_check/vectors").join(file)).find(|p| p.is_file()).unwrap_or_default();
    let r = std::fs::read_to_string(&p).ok();
    if r.is_none() {
        eprintln!("skipped: there is no {file}");
    }
    r
}

/// Lines of `name value`.
#[allow(dead_code)]
pub fn named(file: &str) -> Option<HashMap<String, String>> {
    Some(kept(file)?.lines().filter_map(|l| l.split_once(' ')).map(|(k, v)| (k.into(), v.into())).collect())
}

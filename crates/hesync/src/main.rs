use anyhow::{bail, Result};
use std::path::PathBuf;

const HELP: &str = "hesync: one-way mirror of listed data files from a share to a local disk

  hesync plan LIST.yml [--set NAME] [--all]     compare, read only (default)
  hesync pull LIST.yml [--set NAME] [--update] [--max-gb N] [--mb-s N]
                                                copy new files (--update: also files changed at the source;
                                                --mb-s: rate cap for this run, 0 = none)

Never deletes, never writes the source. LIST.yml:
  log: _sync/log.csv     # appended CSV of every copy (relative to the list's folder)
  min_free_gb: 30        # a pull leaving less free space does nothing
  settle_min: 10         # source files changed this recently are skipped
  max_mb_s: 25           # read rate cap in MB/s (0 = none)
  sets:
    - name: NAME
      src: /share/root
      dst: /local/root
      glob: '*.ext'      # names taken from each folder of dirs
      dirs:  {SRC_DIR: DST_DIR}
      files: {SRC_FILE: DST_FILE}";

fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (Some(cmd), Some(list)) = (a.first(), a.get(1)) else {
        println!("{HELP}");
        return Ok(());
    };
    let flag = |f: &str| a.iter().any(|x| x == f);
    let val = |f: &str| a.iter().position(|x| x == f).and_then(|k| a.get(k + 1)).cloned();
    let mut c = hesync::config_read(&PathBuf::from(list))?;
    if let Some(v) = val("--mb-s") {
        c.max_mb_s = v.parse()?;
    }
    let p = hesync::config_plan(&c, val("--set").as_deref())?;
    match cmd.as_str() {
        "plan" => print!("{}", hesync::plan_text(&p, flag("--all"))),
        "pull" => {
            let max = val("--max-gb").map(|v| v.parse::<f64>()).transpose()?;
            let (n, b, bad) = hesync::plan_pull(&c, &p, flag("--update"), max, &mut std::io::stdout())?;
            println!("{n} files, {:.2} GB copied, {bad} failed; log {}", b as f64 / 1e9, c.log.display());
            if bad > 0 {
                std::process::exit(1);
            }
        }
        _ => bail!("unknown command '{cmd}'\n\n{HELP}"),
    }
    Ok(())
}

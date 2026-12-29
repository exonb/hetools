//! Command lines of small programs: positional words, `--key value` / `--key=value` / `-o value` options and
//! `--switch` flags (no value). The program names its switches and the options it knows; anything else is an error.

pub struct Args {
    pub pos: Vec<String>,
    opts: Vec<(String, String)>,
}

/// `args` without the program name. `switches` take no value; `known` are the options that take one (`o` for `-o`).
pub fn parse(args: impl IntoIterator<Item = String>, switches: &[&str], known: &[&str]) -> Result<Args, String> {
    let mut a = Args { pos: vec![], opts: vec![] };
    let mut it = args.into_iter();
    while let Some(x) = it.next() {
        let key = x.strip_prefix("--").or_else(|| x.strip_prefix('-').filter(|k| k.len() == 1));
        let Some(key) = key.filter(|k| !k.is_empty()) else {
            a.pos.push(x);
            continue;
        };
        let (k, inline) = match key.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (key, None),
        };
        if switches.contains(&k) {
            if inline.is_some() {
                return Err(format!("--{k} takes no value"));
            }
            a.opts.push((k.to_string(), String::new()));
        } else if known.contains(&k) {
            let v = match inline {
                Some(v) => v,
                None => it.next().ok_or_else(|| format!("--{k} needs a value"))?,
            };
            a.opts.push((k.to_string(), v));
        } else {
            return Err(format!("unknown option {x}"));
        }
    }
    Ok(a)
}

impl Args {
    /// the last value given for option `k`
    pub fn get(&self, k: &str) -> Option<&str> {
        self.opts.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    pub fn has(&self, k: &str) -> bool {
        self.opts.iter().any(|(n, _)| n == k)
    }
    /// a comma-separated option as its parts
    pub fn list(&self, k: &str) -> Option<Vec<String>> {
        self.get(k).map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
    }
    pub fn get_or(&self, k: &str, d: &str) -> String {
        self.get(k).unwrap_or(d).to_string()
    }
}

/// The `//!` header of a source file: the help text of its program.
pub fn help(src: &str) -> String {
    src.lines().take_while(|l| l.starts_with("//!")).map(|l| l.trim_start_matches("//!").strip_prefix(' ').unwrap_or(l.trim_start_matches("//!"))).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn forms() {
        let v = ["a", "--x", "1", "--y=2", "-o", "f", "--s", "b"].map(String::from);
        let a = super::parse(v, &["s"], &["x", "y", "o"]).unwrap();
        assert_eq!(a.pos, ["a", "b"]);
        assert_eq!((a.get("x"), a.get("y"), a.get("o"), a.has("s")), (Some("1"), Some("2"), Some("f"), true));
        assert!(super::parse(["--z".to_string()], &[], &[]).is_err());
        assert!(super::parse(["--x".to_string()], &[], &["x"]).is_err());
    }
}

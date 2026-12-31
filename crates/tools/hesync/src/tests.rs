use crate::*;
use std::fs;
use std::time::{Duration, SystemTime};

#[test]
fn glob_star() {
    assert!(glob("*.sjc", "a.sjc") && glob("", "x") && glob("a*b*c", "aXXbYc"));
    assert!(!glob("*.sjc", "a.sjc.hesync-part") && !glob("a*b", "ac"));
}

#[test]
fn pull_keeps_local_and_needs_update() {
    let t = std::env::temp_dir().join(format!("hesync_test_{}", std::process::id()));
    let (src, dst) = (t.join("src"), t.join("dst"));
    fs::create_dir_all(src.join("p")).unwrap();
    fs::create_dir_all(dst.join("q")).unwrap();
    let old = SystemTime::now() - Duration::from_secs(3600);
    let put = |p: std::path::PathBuf, b: &[u8]| {
        fs::write(&p, b).unwrap();
        fs::File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
    };
    put(src.join("p/a.sjc"), b"new");
    put(src.join("p/b.sjc"), b"changed!");
    put(dst.join("q/b.sjc"), b"old");
    put(dst.join("q/c.sjc"), b"local only");
    put(src.join("p/skip.txt"), b"not listed");
    let yml = format!(
        "log: log.csv\nmin_free_gb: 0\nsets:\n  - name: s\n    src: '{}'\n    dst: '{}'\n    glob: '*.sjc'\n    dirs: {{p: q}}\n",
        src.display(),
        dst.display()
    );
    fs::write(t.join("l.yml"), yml).unwrap();
    let c = config_read(&t.join("l.yml")).unwrap();
    let p = config_plan(&c, None).unwrap();
    let k = |n: &str| p.iter().find(|i| i.dst.ends_with(n)).unwrap().kind;
    assert_eq!((k("a.sjc"), k("b.sjc"), k("c.sjc")), (Kind::New, Kind::Changed, Kind::LocalOnly));
    plan_pull(&c, &p, false, None, &mut Vec::new()).unwrap();
    assert_eq!(fs::read(dst.join("q/a.sjc")).unwrap(), b"new");
    assert_eq!(fs::read(dst.join("q/b.sjc")).unwrap(), b"old");
    plan_pull(&c, &config_plan(&c, None).unwrap(), true, None, &mut Vec::new()).unwrap();
    assert_eq!(fs::read(dst.join("q/b.sjc")).unwrap(), b"changed!");
    assert!(dst.join("q/c.sjc").exists() && !dst.join("q/skip.txt").exists());
    assert!(config_plan(&c, None).unwrap().iter().all(|i| matches!(i.kind, Kind::Same | Kind::LocalOnly)));
    fs::remove_dir_all(&t).unwrap();
}

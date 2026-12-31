use crate::wire::{fits, name_out, path_in, utf16};

#[test]
fn names() {
    assert!(fits("*.txt", "a.b.TXT") && !fits("*.txt", "a.txt.gz") && fits("a?c", "abc") && !fits("a?c", "ac"));
    assert!(fits("<.txt", "a.b.txt") && fits("ab>>>", "abc") && fits("abc\"*", "abc"));
    assert_eq!(path_in(&utf16("\\a\\b c\\.\\d")).as_deref(), Some("a/b c/d"));
    assert_eq!(path_in(&utf16("a\\..\\b")), None);
    assert_eq!(path_in(&utf16("a:stream")), None);
    assert_eq!(path_in(&name_out("12:30?.csv")).as_deref(), Some("12:30?.csv"));
}

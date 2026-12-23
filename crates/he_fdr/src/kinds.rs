//! Names of the unit types (`Unit::kind`): a process-wide table, filled by the programs as they label their units (`id`). 0 = no type.
use std::sync::{Mutex, OnceLock};

fn table() -> &'static Mutex<Vec<String>> {
    static T: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(vec!["NA".to_string()]))
}

/// The id of a type name (registered on first use; the same name keeps its id for the whole process).
pub fn id(name: &str) -> u16 {
    let mut t = table().lock().expect("kinds table");
    if let Some(i) = t.iter().position(|x| x == name) {
        return i as u16;
    }
    t.push(name.to_string());
    (t.len() - 1) as u16
}

/// The name of a type id ("NA" for 0 or an unknown id).
pub fn name(id: u16) -> String {
    table().lock().expect("kinds table").get(id as usize).cloned().unwrap_or_else(|| "NA".to_string())
}

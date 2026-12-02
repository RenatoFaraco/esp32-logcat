//! Reads the shared cases of `conformance/` (also read by the C++ and the Python suites).

use std::fs;
use std::path::Path;

pub type Row = Vec<String>;

/// The rows of a suite. A file read halfway must not pass: the count is in its header.
pub fn load(suite: &str) -> Vec<Row> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../conformance")
        .join(format!("{suite}_cases.tsv"));
    let content = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let rows: Vec<Row> = content
        .split('\n')
        .filter(|row| !row.is_empty() && !row.starts_with('#'))
        .map(|row| row.split('\t').map(String::from).collect())
        .collect();
    let declared: usize = content
        .lines()
        .find_map(|line| line.strip_prefix("# cases: "))
        .expect("a '# cases: N' line")
        .parse()
        .expect("a number of cases");
    assert_eq!(rows.len(), declared, "{suite}: rows and the declared count");
    assert!(declared > 0);
    rows
}

/// Runs every case and reports all the failures, not only the first.
pub fn check(suite: &str, case: impl Fn(&Row) -> Result<(), String>) {
    let rows = load(suite);
    let failures: Vec<String> = rows
        .iter()
        .filter_map(|row| case(row).err().map(|why| format!("{}: {why}", row[0])))
        .collect();
    assert!(
        failures.is_empty(),
        "{} of {} {suite} cases failed:\n{}",
        failures.len(),
        rows.len(),
        failures.join("\n")
    );
}

pub fn same<T: PartialEq + std::fmt::Debug>(got: &T, expected: &T) -> Result<(), String> {
    if got == expected {
        Ok(())
    } else {
        Err(format!("got {got:?}, expected {expected:?}"))
    }
}

pub fn bytes(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "odd hex: {hex}");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex"))
        .collect()
}

#[allow(dead_code)] // not every suite needs text
pub fn utf8(hex: &str) -> String {
    String::from_utf8(bytes(hex)).expect("UTF-8")
}

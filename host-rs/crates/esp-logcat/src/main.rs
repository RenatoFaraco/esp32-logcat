//! The esp-logcat host tool. Only its version for now: the commands start in #97.

fn main() {
    println!("esp-logcat {}", env!("CARGO_PKG_VERSION"));
}

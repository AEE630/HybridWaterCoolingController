//! Drives the production `src/calibration.rs` through a standalone harness. The GUI binary
//! compiles the same module (`mod calibration;`), so the store is tested where it ships rather
//! than through a copy, and this test target keeps it testable without a Tauri runtime.

#[path = "../src/calibration.rs"]
mod calibration;

#[allow(dead_code)]
#[path = "../src/program_files.rs"]
mod program_files;

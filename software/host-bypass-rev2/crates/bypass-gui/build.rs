//! Tauri build glue: embeds the Windows resource + icon and generates the ACL
//! schemas that `capabilities/default.json` is validated against.
fn main() {
    tauri_build::build();
}

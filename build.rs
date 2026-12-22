#[path = "src/config/revision.rs"]
mod revision;

use std::path::Path;

fn main() {
    let root = Path::new(".");
    for source in revision::SOURCES {
        println!("cargo:rerun-if-changed={source}");
    }
    for path in revision::history(root) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let revision = revision::read(root).unwrap_or_else(|| String::from("unknown"));
    println!("cargo:rustc-env=PLAYDQMJ1_BUILD_REVISION={revision}");
}

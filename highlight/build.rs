use std::path::PathBuf;

fn main() {
    let src =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../grammars/blade/src");
    cc::Build::new()
        .include(&src)
        .file(src.join("parser.c"))
        .warnings(false)
        .compile("tree-sitter-blade");
    println!("cargo:rerun-if-changed=../grammars/blade/src/parser.c");
}

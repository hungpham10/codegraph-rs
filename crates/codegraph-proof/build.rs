//! Build script: generate the `.theory` parser from `src/theory/grammar.lalrpop`.
//!
//! LALRPOP fails the build on a grammar conflict, which is the reason this
//! grammar exists: adding a production that makes operator precedence
//! ambiguous is a compile error instead of a silent behaviour change.

fn main() {
    lalrpop::process_root().expect("generate the .theory parser");
}

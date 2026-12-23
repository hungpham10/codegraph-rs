// modules.no_public — forbid public module declarations.
// Enabled via `[[rhai.rule]] use = "modules.no_public" params = {
//   allow = ["api"],                     # module-name substrings that stay public
//   ignore_paths = ["**/generated/**"],   # globs (repo-relative)
// }`.
//
// Only module declarations are checked (`mod foo` / `pub mod foo`), not public
// functions, types or constants. Visibility comes from the language: Rust
// modules carry an explicit `pub` in their signature, while other languages
// use the exported heuristic (uppercase names).
const ADVICE = "Modules must not be public: keep the module private and expose only the items you need through an explicit re-export. Params: allow (name substrings), ignore_paths (globs).";

fn describe(_params) {
    "Module declarations are not public."
}

fn is_public(sym) {
    // Rust names are conventionally lowercase and visibility is explicit.
    // Matches `pub`, `pub(crate)`, `pub(super)` and `pub(in path)`.
    if sym.language == "rust" {
        return regex_match("^\\s*pub\\b", sym.signature);
    }
    sym.exported
}

fn check(sym) {
    if sym.kind != "module" {
        return false;
    }
    if !is_public(sym) {
        return false;
    }
    for p in (params.allow ?? []) {
        if sym.name.contains(p) {
            return false;
        }
    }
    for p in (params.ignore_paths ?? []) {
        if glob(p, sym.file) {
            return false;
        }
    }
    return #{
        message: "public module `" + sym.name + "` is not allowed (" + sym.file + ":" + sym.line + ")",
        hint: "Drop `pub` and expose only the needed items via explicit `pub use` re-exports. If it is intentionally public API, add its name to params.allow.",
        severity: "required",
    };
}

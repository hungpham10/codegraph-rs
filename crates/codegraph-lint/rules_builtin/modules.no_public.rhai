// modules.no_public — forbid public module-level declarations.
// Enabled via `[[rhai.rule]] use = "modules.no_public" params = {
//   allow = ["VERSION"],                  # name substrings that stay public
//   ignore_paths = ["**/generated/**"],   # globs (repo-relative)
// }`.
//
// A symbol is "module-level" when its scope is global/top-level, so fields,
// locals and parameters (nested scopes) never trigger. Visibility comes from
// the language: Rust declarations carry an explicit `pub` in their signature,
// while other languages use the exported heuristic (uppercase names).
const ADVICE = "Top-level (module/file/package-scope) declarations must not be public: expose them through an explicit re-export or keep them private. Params: allow (name substrings), ignore_paths (globs).";

fn describe(_params) {
    "Module-level declarations are not public."
}

fn is_public(sym) {
    // Rust names are conventionally lowercase and visibility is explicit, so
    // the uppercase-name heuristic is wrong there (it would flag every private
    // struct/enum). Read the visibility modifier from the signature instead.
    // Matches `pub`, `pub(crate)`, `pub(super)` and `pub(in path)`.
    if sym.language == "rust" {
        return regex_match("^\\s*pub\\b", sym.signature);
    }
    sym.exported
}

fn check(sym) {
    // Fields, locals and parameters live in a non-global scope: not module-level.
    let top_level = sym.scope == "global" || sym.scope == "module"
        || sym.scope == "file" || sym.scope == "package";
    // A Rust module nested inside another inline module is scoped under its
    // parent (`object_field`) but is still a module-level declaration.
    let nested_module = sym.language == "rust" && sym.kind == "module"
        && sym.scope == "object_field";
    if !top_level && !nested_module {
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
        message: "public module-level " + sym.kind + " " + sym.name + " is not allowed (" + sym.file + ":" + sym.line + ")",
        hint: "Drop `pub` / the export, or expose it only through an explicit re-export. If it is intentionally public API, add its name to params.allow.",
        severity: "required",
    };
}

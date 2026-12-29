// style.no_underscore_prefix — reject variables and parameters whose name
// starts with `_`.
//
// A leading underscore is the "intentionally unused" convention in Rust, Go and
// Python. This repo treats it as a signal that the declaration is dead: either
// use the value or delete it (keep `_` alone for a deliberately discarded
// binding).
//
// Enabled via
// `[[rhai.rule]] use = "style.no_underscore_prefix" params = { allow = ["_guard"] }`.
// `allow` is a list of globs exempt from the rule.
const ADVICE = "Name identifiers without a leading `_`; use `_` alone for a discarded binding.";

fn describe(params) {
    let allow = params.allow ?? [];
    if allow.len() == 0 {
        "Variables and parameters must not start with `_`."
    } else {
        "Variables and parameters must not start with `_` (except: " + allow.join(", ") + ")."
    }
}

fn check_ident(sym) {
    if sym.name == "_" { return false; }
    if !sym.name.starts_with("_") { return false; }
    for g in (params.allow ?? []) {
        if glob(g, sym.name) { return false; }
    }
    #{
        message: "`" + sym.name + "` has a leading underscore",
        hint: "rename `" + sym.name + "` without the `_` prefix, or remove the unused declaration"
    }
}

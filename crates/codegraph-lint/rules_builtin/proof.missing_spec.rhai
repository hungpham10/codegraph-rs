// proof.missing_spec — every function should declare a contract.
//
// Enabled via `[[rhai.rule]] use = "proof.missing_spec" params = { ... }`.
// Only active when `[proof] theory_files` lists at least one file; without it
// the engine does not publish `has_spec`, so this rule stays silent rather than
// reporting every function as uncovered.
//
// Params:
//   kinds      — symbol kinds to require a contract for (default function+method)
//   skip_tests — ignore symbols in test files (default true: tests need no spec)
const ADVICE = "Functions carry a requires/ensures contract in a .theory file.";

fn describe(params) {
    "Every function declares a contract in [proof] theory_files."
}

fn is_test_file(file) {
    file.contains("_test.")
        || file.contains("/test_")
        || file.contains(".test.")
        || file.contains(".spec.")
}

fn check(sym) {
    // Absent `has_spec` means the repo tracks no theory files: nothing to check.
    if !sym.contains("has_spec") {
        return false;
    }
    let kinds = params.kinds ?? ["function", "method"];
    let wanted = false;
    for k in kinds {
        if sym.kind == k {
            wanted = true;
            break;
        }
    }
    if !wanted {
        return false;
    }
    if (params.skip_tests ?? true) && is_test_file(sym.file) {
        return false;
    }
    if sym.has_spec {
        return false;
    }
    #{
        message: "`" + sym.name + "` has no spec",
        hint: "add `fn " + sym.name + " { requires …; ensures …; }` to a .theory file listed in [proof] theory_files"
    }
}

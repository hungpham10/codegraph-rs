// testing.file.only_tests — test files hold test functions, not production code.
//
// Symbol rule (`check`): enable it scoped to test files, e.g.
// `[[rhai.rule]] use = "testing.file.only_tests" paths = ["**/*_test.go"]`.
// Params:
//   prefixes                 — name prefixes that mark a test function
//   allow_unexported_helpers — keep unexported helper functions in test files
//                              (default true; exported helpers still flag)
const ADVICE = "Test files contain test functions; production code lives elsewhere.";

fn describe(params) {
    let prefixes = params.prefixes ?? ["Test", "Benchmark", "Example", "Fuzz"];
    "Test files only contain " + prefixes.join("/") + " functions."
}

fn check(sym) {
    if sym.kind != "function" && sym.kind != "method" {
        return false;
    }
    for p in (params.prefixes ?? ["Test", "Benchmark", "Example", "Fuzz"]) {
        if sym.name.starts_with(p) {
            return false;
        }
    }
    // `init` is test setup, not production surface.
    if sym.name == "init" {
        return false;
    }
    if sym.kind == "method" {
        return #{
            message: "test file declares method `" + sym.name + "`",
            hint: "declare methods on the production type; test files stay limited to test functions"
        };
    }
    if (params.allow_unexported_helpers ?? true) && !sym.exported {
        return false;
    }
    #{
        message: "test file declares non-test function `" + sym.name + "`",
        hint: "move production code to a source file; keep only Test/Benchmark/Example/Fuzz functions in test files"
    }
}

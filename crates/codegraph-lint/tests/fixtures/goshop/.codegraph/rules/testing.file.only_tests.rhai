// testing.file.only_tests — test files hold test functions, not production code.
//
// Symbol rule (`check`): enable it scoped to test files, e.g.
// `[[rhai.rule]] use = "testing.file.only_tests" paths = ["**/*_test.go"]`.
// Params:
//   prefixes                 — name prefixes that mark a test function
//   allow_unexported_helpers — keep unexported helper functions in test files
//                              (default true; exported helpers still flag)
//   test_type_suffix         — extension marking a test file (default "_test.go").
//                              A method whose receiver type is declared in a test
//                              file implements a test helper (a driver.Conn mock,
//                              say), so it is not production surface.
const ADVICE = "Test files contain test functions; production code lives elsewhere.";

fn describe(params) {
    let prefixes = params.prefixes ?? ["Test", "Benchmark", "Example", "Fuzz"];
    "Test files only contain " + prefixes.join("/") + " functions."
}

fn is_test_only_type(sym, params) {
    if (sym.type_name ?? "") == "" {
        return false;
    }
    let type_file = sym.type_file ?? "";
    if type_file == "" {
        return false;
    }
    let suffix = params.test_type_suffix ?? "_test.go";
    // Same file counts: this rule already only runs on test files.
    type_file == sym.file || type_file.ends_with(suffix)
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
    // Methods on fakes/mocks/stubs are implementation detail of a test helper,
    // not production surface — e.g. driver.Conn's Close on a *fakeConn.
    if sym.kind == "method" && is_test_only_type(sym, params) {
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

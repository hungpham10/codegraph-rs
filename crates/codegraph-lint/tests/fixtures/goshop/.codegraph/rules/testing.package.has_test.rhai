// testing.package.has_test — every package with source files ships a test file.
//
// Directory rule (`check_dir`). Params:
//   suffix      — source-file suffix that makes a directory a package (".go")
//   test_suffix — suffix that marks a test file ("_test.go")
//
// The check only needs a test *file* to exist; per-function coverage is
// `testing.missing_test`.
const ADVICE = "Every package with source files has at least one test file.";

fn describe(params) {
    let suffix = params.suffix ?? ".go";
    let test_suffix = params.test_suffix ?? "_test.go";
    "Every directory with `" + suffix + "` files needs a `" + test_suffix + "` file."
}

fn check_dir(dir, files) {
    let suffix = params.suffix ?? ".go";
    let test_suffix = params.test_suffix ?? "_test.go";
    let sources = [];
    let tested = false;
    for f in files {
        if !f.path.ends_with(suffix) {
            continue;
        }
        if f.path.ends_with(test_suffix) {
            tested = true;
        } else {
            sources.push(f);
        }
    }
    if sources.len() == 0 || tested {
        return false;
    }
    let first = sources[0];
    #{
        message: "package `" + dir + "` has no test file",
        hint: "add a `" + test_suffix + "` file with at least one test function covering `" + first.path + "`",
        file: first.path,
        line: 1
    }
}

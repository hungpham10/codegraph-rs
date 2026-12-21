// architecture.entrypoint.no_main — shared packages must not define `main`.
//
// Directory rule (`check_dir`): scope it to shared-code dirs, e.g.
// `[[rhai.rule]] use = "architecture.entrypoint.no_main" paths = ["pkgs/**"]`.
const ADVICE = "Shared packages must not define `main`; programs live in `cmd/<name>/`.";

fn describe(params) {
    "Shared packages must not define `main`; programs live in `cmd/<name>/`."
}

fn check_dir(dir, files) {
    for f in files {
        for s in f.symbols {
            if s.kind == "function" && s.name == "main" {
                return #{
                    message: "`main` is defined in non-entrypoint directory `" + dir + "`",
                    hint: "move the program to `cmd/<name>/main.go`; keep shared packages free of `main`",
                    file: s.file,
                    line: s.line,
                    symbol: "main"
                };
            }
        }
    }
    false
}

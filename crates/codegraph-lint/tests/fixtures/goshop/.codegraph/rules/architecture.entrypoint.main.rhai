// architecture.entrypoint.main — an entrypoint directory defines exactly one
// `main` function.
//
// Directory rule (`check_dir`): scope it to entrypoint dirs in the policy, e.g.
// `[[rhai.rule]] use = "architecture.entrypoint.main" paths = ["cmd/*", "cmd/**"]`.
const ADVICE = "Each entrypoint directory defines exactly one `main` function.";

fn describe(params) {
    "Each entrypoint directory defines exactly one `main` function."
}

fn check_dir(dir, files) {
    let mains = [];
    for f in files {
        for s in f.symbols {
            if s.kind == "function" && s.name == "main" {
                mains.push(s);
            }
        }
    }
    if mains.len() == 1 {
        return false;
    }
    if mains.len() == 0 {
        return #{
            message: "entrypoint directory `" + dir + "` defines no `main` function",
            hint: "add `package main` with `func main()` — one program per entrypoint directory"
        };
    }
    let extra = mains[1];
    #{
        message: "entrypoint directory `" + dir + "` defines " + mains.len() + " `main` functions",
        hint: "give each program its own directory; keep exactly one `main` per entrypoint",
        file: extra.file,
        line: extra.line,
        symbol: "main"
    }
}

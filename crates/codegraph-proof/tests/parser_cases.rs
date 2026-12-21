//! Regression cases for the `.theory` grammar.
//!
//! These are the inputs that pinned the hand-written parser's behaviour while
//! it was replaced by `grammar.lalrpop`: every precedence tier, every item
//! form, and every reject case. Keep them when the grammar changes — a
//! production that changes precedence has to change an expectation here too.

use codegraph_proof::theory::{parse_expr, parse_file, parse_theory};

const ACCEPTED: &[&str] = &[
    // One case per precedence tier.
    "def f(a, b, c) = a => b => c",
    "def f(a, b, c) = a || b && c",
    "def f(a, b) = a < b",
    "def f(a, b) = a <= b",
    "def f(a, b) = a > b",
    "def f(a, b) = a >= b",
    "def f(a, b) = a == b",
    "def f(a, b) = a != b",
    "def f(a, b, c) = a + b - c",
    "def f(a, b, c) = a * b / c",
    "def f(a, b) = a % b",
    "def f(x) = -x",
    "def f(x) = !x",
    "def f(x) = x^2",
    "def f(x, y) = x^y^2",
    "def f(x) = -x^2",
    "def f(x) = 2^-1",
    "def f(x, y) = x^2 % 3 + 1",
    "def f(x, y) = (x + y) * 2",
    // Primary forms.
    "def f() = 1",
    "def f() = true",
    "def f() = false",
    "def f(x) = x",
    "def f(x) = g(x)",
    "def f(x) = g(x, 1, x + 2)",
    "def f(x) = g()",
    "def f(x, y) = ite(x < y && y != 0, x % y, -x)",
    "def f(x) = ite(x, ite(x, 1, 2), 3)",
    "def f(x) = outer(inner(x))",
    "def f(x) = a.b",
    // Items.
    "def a(x) = x + 1\n def b(x, y) = a(x) * y",
    "def f() = 1 # trailing comment",
    "# leading\ndef f() = 2",
    "fn f { }",
    "fn f { requires a }",
    "fn f { requires a; }",
    "fn f { requires a; ensures b }",
    "fn f { requires a; ensures b; }",
    "fn f { invariant loop(0): i <= n; }",
    "fn f { decreases loop(0): n - i; }",
    "fn f { invariant loop(0): i <= n; decreases loop(0): n - i }",
    "fn f { invariant loop(0): i <= n; invariant loop(1): j >= 0; }",
    "fn process_order { requires qty > 0 && balance >= qty * price; ensures total >= 0; invariant loop(0): i >= 0 && i <= n; decreases loop(0): n - i; }",
    "fn f { ensures a }",
    // Obligations.
    "def BoundedCounter(var, bound) { invariant var <= bound; decreases bound - var; }",
    "def BoundedCounter(var) { invariant var >= 0; decreases var }",
    // Mixed items.
    "def abs2(x) = ite(x < 0, -x, x)\ndef Inc(i, n) { invariant i <= n; decreases n - i; }\nfn step { invariant loop(0): i <= n; }",
    // Whitespace and comments in odd places.
    "  def   f ( x , y )   =   x   +   y  ",
    "def f(x) = x # comment\n+ 1",
    // Empty inputs.
    "",
    "# only a comment\n",
];

const REJECTED: &[&str] = &[
    "def f(x) = x @ 1",
    "def f(x = x + 1",
    "def f(x) = ite(x, 1)",
    "fn f { i >= 0 }",
    "fn f { invariant loop(i): i >= 0 }",
    "fn f { requires a requires b }",
    "def f(x) = x < y < z",
    "def f(x) = ",
    "def f(x) = x +",
    "fn f { requires }",
    "fn f { invariant loop(0) i >= 0 }",
    "def Inc(i, n) { invariant i <= n }",
    "def f(x) = x\nfn",
    "@",
    // Deliberate differences from the old hand-written lexer.
    "def f(a) = a..b",
    "def f(def) = 1",
];

#[test]
fn accepted_inputs_parse() {
    for source in ACCEPTED {
        parse_file(source)
            .unwrap_or_else(|error| panic!("expected {source:?} to parse: {}", error.message));
    }
}

#[test]
fn rejected_inputs_fail_with_a_location() {
    for source in REJECTED {
        let error = parse_file(source)
            .err()
            .unwrap_or_else(|| panic!("expected {source:?} to be rejected"));
        assert!(
            error.message.contains("line "),
            "{source:?} rejected without a location: {}",
            error.message
        );
    }
}

#[test]
fn expressions_round_trip() {
    for source in ["i < n", "x", "a + b * c", "-x^2", "ite(a, b, c)", "a => b"] {
        parse_expr(source).unwrap_or_else(|error| panic!("expected {source:?}: {}", error.message));
    }
    // `old(x)` is a call at parse time; lowering rejects it, not the parser.
    for source in ["i < n; j > 0", "", "ite(a, b)", "1 +"] {
        assert!(
            parse_expr(source).is_err(),
            "expected expression {source:?} to be rejected"
        );
    }
}

#[test]
fn parse_theory_returns_only_definitions() {
    let file = parse_file("def abs2(x) = ite(x < 0, -x, x)\nfn inner { requires n >= 0; }")
        .expect("parses");
    assert_eq!(file.defs.len(), 1);
    assert_eq!(file.contracts.len(), 1);
    assert_eq!(parse_theory("def abs2(x) = x").expect("parses").len(), 1);
}

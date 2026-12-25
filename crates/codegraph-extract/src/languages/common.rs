//! Generic semgraph-style parser engine.
//!
//! Một `LangSpec` mô tả cú pháp một ngôn ngữ (declaration nodes, call rules,
//! marker rules) và `run_spec` chạy pipeline 2 pass trên tree-sitter tree:
//!
//! 1. **Symbol pass** — collect symbol declarations với id local (≥ `SYMBOL_BASE`),
//!    scope stack (class → ObjectField, function → Local/Parameter), type_name cho
//!    variable/field/param + resolve `type_ref` trong cùng file.
//! 2. **Chain pass** — với mỗi function/method, walk body phát marker
//!    (`IF_TRUE`/`IF_FALSE`/`BRANCH_END`, `LOOP`/`LOOP_BACK`, `SWITCH_CASE`/
//!    `SWITCH_END`, `RETURN`/`BREAK`/`CONTINUE`/`THROW`) + placeholder `0` cho
//!    call site (kèm `CallRecord`) — tầng `GraphIndex::ingest` resolve sau.
//!
//! Kết quả là `codegraph_graph::ParseResult` — input của pipeline 2 phase.

use crate::languages::effects::classify_effect;
use crate::languages::flows::{classify_flow, FlowHit};
use codegraph_core::FlowMarker;
use codegraph_core::{
    Annotation, CallRecord, Result, ScopeLevel, Symbol, SymbolKind, MARKER_BRANCH_END,
    MARKER_BREAK, MARKER_CALL_ENTER, MARKER_CALL_EXIT, MARKER_CATCH_START, MARKER_CONTINUE,
    MARKER_FINALLY_END, MARKER_FINALLY_START, MARKER_IF_FALSE, MARKER_IF_TRUE, MARKER_LOOP,
    MARKER_LOOP_BACK, MARKER_RETURN, MARKER_STMT_END, MARKER_SWITCH_CASE, MARKER_SWITCH_CLOSE,
    MARKER_SWITCH_END, MARKER_SWITCH_START, MARKER_THROW, MARKER_TRY_END, MARKER_TRY_START,
    SYMBOL_BASE,
};
use codegraph_graph::{FileDeps, FnPtrAssign, ParseResult};
use std::collections::HashMap;
use tree_sitter::{Node, Parser, Tree};

/// Custom call-name extractor: `(call node, src) -> tên callee đầy đủ`.
pub type CallNameFn = fn(&Node, &[u8]) -> Option<String>;

/// Structural target hint: `(call node, src) -> (class, method)` — VD Java class
/// literal `Foo.class.bar()` → `("Foo", "bar")`. Trả `(None, None)` nếu không có.
pub type TargetFn = fn(&Node, &[u8]) -> (Option<String>, Option<String>);

/// Post-process class symbol: `(class node, src) -> type_name` (VD TS heritage).
pub type ClassTypeFn = fn(&Node, &[u8]) -> Option<String>;

/// Gán function pointer: `(node, src) -> (var, target)`.
pub type FnPtrAssignFn = fn(&Node, &[u8]) -> Option<(String, String)>;

/// File deps (package/imports): root node -> FileDeps.
pub type FileDepsFn = fn(&Node, &[u8]) -> Option<FileDeps>;

/// Tìm name node cho hàm anonymous theo ngữ cảnh gán (`var a = function(){}`,
/// `f = lambda: ...`) — node trả về làm cả name lẫn line để 2 pass khớp nhau.
pub type ContextNameFn = for<'a> fn(&Node<'a>) -> Option<Node<'a>>;

/// Một call-site rule: node kind nào là call + callee field + cách lấy tên.
#[derive(Clone, Copy)]
pub struct CallRule {
    pub kind: &'static str,
    /// Field chứa callee expression. Chuỗi rỗng = dùng named child đầu tiên.
    pub callee_field: &'static str,
    /// Field chứa argument list.
    pub arguments_field: &'static str,
    pub name_fn: Option<CallNameFn>,
    pub target_fn: Option<TargetFn>,
}

/// Declarative spec của một ngôn ngữ — gom 3 nhóm: base / `hooks` (các
/// callback tùy ngôn ngữ, mặc định none) / `markers` (control-flow rules).
/// Mỗi language file chỉ khai field KHÁC default (FRU `..X::dflt()` hợp lệ
/// trong `static`).
pub struct LangSpec {
    pub language_name: &'static str,
    pub extensions: &'static [&'static str],
    pub ts_language: fn() -> tree_sitter::Language,
    /// (node kind, SymbolKind) — declaration nodes.
    pub decls: &'static [(&'static str, SymbolKind)],
    /// Node kinds có body function — chain được build cho từng decl này.
    pub func_kinds: &'static [&'static str],
    /// Class-like node kinds — children thuộc ObjectField scope.
    pub class_kinds: &'static [&'static str],
    /// Module-like node kinds — nó thành phần của `module_path` (namespace,
    /// `mod`, package_clause…), push vào scope stack nhưng không làm ObjectField.
    pub module_kinds: &'static [&'static str],
    /// Parameter node kinds — scope Parameter, scope_id = function chứa.
    pub param_kinds: &'static [&'static str],
    /// Container node chứa parameter (Python `parameters`) — walker special-
    /// case: identifier / typed_parameter / default_parameter con → Parameter.
    pub param_container_kinds: &'static [&'static str],
    /// `self.attr = <expr>` trong method → Field symbol (type từ RHS) —
    /// Python/Ruby convention.
    pub field_from_self_attr: bool,
    /// Annotation node kinds (VD Java `annotation`/`marker_annotation`).
    pub annotation_kinds: &'static [&'static str],
    /// Call rules.
    pub calls: &'static [CallRule],
    /// Cho phép dùng field `type` làm tên khi thiếu name/declarator (VD Rust
    /// `impl Foo` — tên nằm ở `type`). Bật cho ngôn ngữ không có node kind
    /// xung đột (C# `variable_declaration{type}` phải để false).
    pub name_type_fallback: bool,
    /// Rust: tách `struct Foo` (def) và `impl Foo` (impl) thành 2 symbol Class
    /// cùng tên, methods scoped vào impl. Bật flag để re-parent methods từ impl
    /// về symbol def cùng tên (xem `link_impl_methods_to_def`). Chỉ bật cho Rust.
    pub link_impl_methods: bool,
    /// Callback tùy ngôn ngữ — mặc định [`HookSpec::none()`].
    pub hooks: HookSpec,
    /// Control-flow/marker rules + field names — mặc định [`MarkerSpec::dflt()`].
    pub markers: MarkerSpec,
}

impl LangSpec {
    /// Base defaults (các field bắt buộc — language/decls/calls — language
    /// file PHẢI ghi đè; placeholder here chỉ để FRU hợp lệ).
    pub const fn dflt() -> Self {
        Self {
            language_name: "",
            extensions: &[],
            ts_language: unspecified_ts_language,
            decls: &[],
            func_kinds: &[],
            class_kinds: &[],
            module_kinds: &[],
            param_kinds: &[],
            param_container_kinds: &[],
            field_from_self_attr: false,
            annotation_kinds: &[],
            calls: &[],
            name_type_fallback: false,
            link_impl_methods: false,
            hooks: HookSpec::none(),
            markers: MarkerSpec::dflt(),
        }
    }
}

/// Placeholder cho [`LangSpec::dflt`] — language file không đặt `ts_language`
/// sẽ panic lúc parse (không bao giờ chạy trong thực tế).
fn unspecified_ts_language() -> tree_sitter::Language {
    unreachable!("LangSpec.ts_language must be set per language")
}

/// Callback tùy ngôn ngữ — hầu hết là `None`; ngôn ngữ có hook mới ghi đè
/// qua FRU: `hooks: HookSpec { receiver_fn: Some(..), ..HookSpec::none() }`.
#[allow(clippy::type_complexity)]
pub struct HookSpec {
    /// Lấy type_name cho class symbol (TS `extends`/`implements` heritage).
    pub class_type_name: Option<ClassTypeFn>,
    /// Trait/interface mà impl block hiện thực (Rust `impl Display for Foo`,
    /// Java `implements A, B`, C++ base class).
    pub impl_trait_fn: Option<ClassTypeFn>,
    /// Refine SymbolKind theo nội dung node (Go: `type_spec` có body
    /// `interface_type` → Interface). Trả `None` để giữ kind từ `decls`.
    pub refine_kind_fn: Option<fn(&Node) -> Option<SymbolKind>>,
    /// Nhận gán function pointer (C/C++ `p = f;`, Go `handler := process`) —
    /// quét full-tree, không phụ thuộc chain.
    pub fn_ptr_assign_fn: Option<FnPtrAssignFn>,
    /// Receiver base type của method (Go `func (f *File) Write` → `"File"`)
    /// — nguyên liệu method-set matching; gán vào `Symbol.type_name`.
    pub receiver_fn: Option<ClassTypeFn>,
    /// Signature key chuẩn hóa `(param_types)(result_types)` cho
    /// function/method — method-set matching so cả signature.
    pub sig_key_fn: Option<ClassTypeFn>,
    /// Signature text cho typedef/type_definition (C `typedef int (*cb)(int)`
    /// — underlying type nằm trong declarator, field `type` chỉ giữ return).
    pub typedef_sig_fn: Option<ClassTypeFn>,
    /// Package + imports của file (Go package_clause/import_declaration) —
    /// gọi 1 lần trên root node.
    pub file_deps_fn: Option<FileDepsFn>,
    /// Hàm anonymous gán qua biến/property: mượn tên theo ngữ cảnh
    /// (JS `var a = function(){}`, Py `f = lambda: ...`).
    pub anonymous_name_fn: Option<ContextNameFn>,
    /// Node kind của giá trị gán là hàm anonymous — decl Variable/Constant
    /// chứa nó bị bỏ để tránh trùng tên với Function từ `anonymous_name_fn`.
    pub value_func_kinds: &'static [&'static str],
}

impl HookSpec {
    pub const fn none() -> Self {
        Self {
            class_type_name: None,
            impl_trait_fn: None,
            refine_kind_fn: None,
            fn_ptr_assign_fn: None,
            receiver_fn: None,
            sig_key_fn: None,
            typedef_sig_fn: None,
            file_deps_fn: None,
            anonymous_name_fn: None,
            value_func_kinds: &[],
        }
    }
}

/// Control-flow/marker rules + field names — mỗi ngôn ngữ khai phần khác
/// default (field names chuẩn: condition/consequence/alternative/body).
pub struct MarkerSpec {
    /// Node kinds launch goroutine (`go_statement`) — marker GO trong chain.
    pub go_stmt_kinds: &'static [&'static str],
    /// Node kinds defer call (`defer_statement`) — marker DEFER trong chain.
    pub defer_kinds: &'static [&'static str],
    /// Node kinds await (`await`, `await_expression`) — marker AWAIT trong
    /// chain (async boundary: call bên trong mang ngữ cảnh await).
    pub await_kinds: &'static [&'static str],
    pub if_kinds: &'static [&'static str],
    pub elif_kinds: &'static [&'static str],
    /// Block-like node kinds — fallback consequence/alternative khi thiếu field
    /// (VD Swift `if` dùng node `statements` trần, không có consequence field).
    pub if_block_kinds: &'static [&'static str],
    pub loop_kinds: &'static [&'static str],
    pub switch_kinds: &'static [&'static str],
    /// Wrapper node quanh case children (VD Java `switch_block`).
    pub switch_block_kinds: &'static [&'static str],
    pub switch_case_kinds: &'static [&'static str],
    pub switch_default_kinds: &'static [&'static str],
    pub return_kinds: &'static [&'static str],
    pub break_kinds: &'static [&'static str],
    pub continue_kinds: &'static [&'static str],
    pub throw_kinds: &'static [&'static str],
    pub try_kinds: &'static [&'static str],
    pub except_kinds: &'static [&'static str],
    pub try_else_kinds: &'static [&'static str],
    pub finally_kinds: &'static [&'static str],
    // ── field names ──
    pub if_cond_field: &'static str,
    pub if_cons_field: &'static str,
    pub if_alt_field: &'static str,
    pub body_field: &'static str,
}

impl MarkerSpec {
    pub const fn dflt() -> Self {
        Self {
            go_stmt_kinds: &[],
            defer_kinds: &[],
            await_kinds: &[],
            if_kinds: &[],
            elif_kinds: &[],
            if_block_kinds: &[],
            loop_kinds: &[],
            switch_kinds: &[],
            switch_block_kinds: &[],
            switch_case_kinds: &[],
            switch_default_kinds: &[],
            return_kinds: &[],
            break_kinds: &[],
            continue_kinds: &[],
            throw_kinds: &[],
            try_kinds: &[],
            except_kinds: &[],
            try_else_kinds: &[],
            finally_kinds: &[],
            if_cond_field: "condition",
            if_cons_field: "consequence",
            if_alt_field: "alternative",
            body_field: "body",
        }
    }
}

// ==================== Pipeline ====================

/// Chạy pipeline đầy đủ cho một file → `ParseResult` (input của `GraphIndex::ingest`).
pub fn run_spec(
    spec: &'static LangSpec,
    path: &str,
    language: &str,
    source: &str,
) -> Result<ParseResult> {
    let tree = parse_tree(spec, source)?;
    let root = tree.root_node();
    let src = source.as_bytes();

    // ── Pass 1: symbols ──
    let mut ctx = SymbolCtx {
        src,
        file: path,
        language,
        symbols: Vec::new(),
        next_id: SYMBOL_BASE,
        scope_stack: Vec::new(),
    };
    collect_symbols(&root, &mut ctx, spec);
    let mut symbols = ctx.symbols;
    resolve_type_refs(&mut symbols);
    if spec.link_impl_methods {
        link_impl_methods_to_def(&mut symbols);
    }

    // func_index: (name, line) → id — overload-safe (method trùng tên khác line).
    let func_index: HashMap<(String, u32), u64> = symbols
        .iter()
        .filter(|s| matches!(s.kind, SymbolKind::Function | SymbolKind::Method))
        .map(|s| ((s.name.clone(), s.line), s.id))
        .collect();

    // class_index: (name, line) → id — cho chain tối thiểu của class-like node.
    let class_index: HashMap<(String, u32), u64> = symbols
        .iter()
        .filter(|s| {
            matches!(
                s.kind,
                SymbolKind::Class | SymbolKind::Interface | SymbolKind::Enum | SymbolKind::Module
            )
        })
        .map(|s| ((s.name.clone(), s.line), s.id))
        .collect();

    // ── Pass 2: chains ──
    let mut chains: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut calls: Vec<CallRecord> = Vec::new();
    collect_chains(
        &root,
        src,
        spec,
        &func_index,
        &class_index,
        &mut chains,
        &mut calls,
    );

    Ok(ParseResult {
        path: path.to_string(),
        language: language.to_string(),
        bytes: source.len() as u64,
        lines: source.lines().count() as u32,
        symbols,
        chains,
        calls,
        fn_ptr_assigns: collect_fn_ptr_assigns(&root, src, spec),
        file_deps: spec.hooks.file_deps_fn.and_then(|f| f(&root, src)),
    })
}

/// Quét full-tree thu gán function pointer (`spec.hooks.fn_ptr_assign_fn`) — gồm cả
/// assignment ở scope toàn cục (`zend_compile_file = compile_file;`) mà pass
/// chain (chỉ đi vào function body) không thấy.
fn collect_fn_ptr_assigns(root: &Node, src: &[u8], spec: &LangSpec) -> Vec<FnPtrAssign> {
    let Some(f) = spec.hooks.fn_ptr_assign_fn else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![*root];
    while let Some(n) = stack.pop() {
        if let Some((var, target)) = f(&n, src) {
            out.push(FnPtrAssign {
                var,
                target,
                line: n.start_position().row as u32 + 1,
            });
        }
        let mut cursor = n.walk();
        for ch in n.children(&mut cursor) {
            stack.push(ch);
        }
    }
    out
}

fn parse_tree(spec: &'static LangSpec, source: &str) -> Result<Tree> {
    let mut parser = Parser::new();
    parser
        .set_language(&(spec.ts_language)())
        .map_err(|e| crate::parse_err(format!("set_language: {e}")))?;
    parser
        .parse(source, None)
        .ok_or_else(|| crate::parse_err("parse failed"))
}

// ==================== Pass 1: symbols ====================

struct SymbolCtx<'a> {
    src: &'a [u8],
    file: &'a str,
    language: &'a str,
    symbols: Vec<Symbol>,
    next_id: u64,
    /// Scope owner stack: `(id, kind, name)` — innermost scope của node đang xét.
    /// kind = Class/Module/Function; dùng để tính scope, module_path, type_name.
    scope_stack: Vec<(u64, ScopeKind, String)>,
}

/// Loại scope owner trong stack — dùng để phân biệt class/module/function khi
/// tính `module_path` và `type_name` cho symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Class,
    Module,
    Function,
}

fn collect_symbols(node: &Node, ctx: &mut SymbolCtx, spec: &'static LangSpec) {
    let k = node.kind();
    // Parameter container (Python `parameters`): identifier / typed_parameter /
    // default_parameter con → Parameter symbol với type (nếu có type hint).
    if spec.param_container_kinds.contains(&k) {
        if let Some(&(fid, _, _)) = ctx.scope_stack.last() {
            for ch in named_children(node) {
                let (name_node, type_node) = match ch.kind() {
                    "identifier" => (Some(ch), None),
                    // Python: typed/default param; TS: required/optional param
                    // (name ở field `pattern`, type ở field `type`); Ruby:
                    // optional/keyword param (identifier con đầu); Scala:
                    // parameter (field name + type).
                    "typed_parameter" | "default_parameter" | "required_parameter"
                    | "optional_parameter" | "keyword_parameter" | "parameter" => {
                        let name = ch
                            .child_by_field_name("name")
                            .or_else(|| ch.child_by_field_name("pattern"))
                            .or_else(|| {
                                // typed_parameter (Python): identifier con
                                // TRỰC TIẾP đầu tiên (first_identifier duyệt
                                // DFS từ cuối → dính type).
                                let mut cursor = ch.walk();
                                let mut found = None;
                                for g in ch.children(&mut cursor) {
                                    if g.kind() == "identifier" {
                                        found = Some(g);
                                        break;
                                    }
                                }
                                found
                            });
                        (name, ch.child_by_field_name("type"))
                    }
                    "rest_pattern" | "splat_parameter" => {
                        // JS `...args` / Ruby `*args` — identifier con duy nhất.
                        let mut cursor = ch.walk();
                        let found = ch.children(&mut cursor).find(|g| g.kind() == "identifier");
                        (found, None)
                    }
                    // Destructuring (`{a, b}`, `[x, y]`) — không tên đơn, bỏ.
                    _ => (None, None),
                };
                let Some(name_node) = name_node else {
                    continue;
                };
                let Some(pname) = text(&name_node, ctx.src) else {
                    continue;
                };
                if pname.is_empty() {
                    continue;
                }
                let id = ctx.next_id;
                ctx.next_id += 1;
                ctx.symbols.push(Symbol {
                    id,
                    name: pname,
                    kind: SymbolKind::Parameter,
                    scope: ScopeLevel::Parameter,
                    scope_id: fid,
                    type_ref: 0,
                    // TS type_annotation text = ": Database" — bỏ ':' + trim.
                    type_name: type_node
                        .and_then(|t| text(&t, ctx.src))
                        .map(|t| {
                            t.trim_start_matches(':')
                                .trim()
                                .trim_end_matches('?')
                                .to_string()
                        })
                        .filter(|t| !t.is_empty()),
                    file: ctx.file.to_string(),
                    line: name_node.start_position().row as u32 + 1,
                    end_line: name_node.end_position().row as u32 + 1,
                    signature: None,
                    doc: None,
                    annotations: Vec::new(),
                    language: ctx.language.to_string(),
                    impl_trait: None,
                    sig_key: None,
                    module_path: None,
                });
            }
        }
        // KHÔNG return — default_value có thể chứa call (`x=f()`).
    }

    // `self.attr = <expr>` trong method → Field (type từ RHS: `Database()`
    // → "Database", identifier → text) — nguyên liệu instance-attr typing.
    if spec.field_from_self_attr && k == "assignment" {
        let left = node.child_by_field_name("left");
        let is_self_attr = left.is_some_and(|left| {
            if left.kind() != "attribute" {
                return false;
            }
            let Some(obj) = left.child_by_field_name("object") else {
                return false;
            };
            text(&obj, ctx.src).as_deref() == Some("self")
                && left
                    .child_by_field_name("attribute")
                    .and_then(|a| text(&a, ctx.src))
                    .is_some()
        });
        let attr_info = left
            .unwrap()
            .child_by_field_name("attribute")
            .and_then(|a| text(&a, ctx.src).map(|t| (a, t)));
        if is_self_attr {
            let Some((attr, fname)) = attr_info else {
                return;
            };
            // Class scope gần nhất trong stack (method đang đứng trong class).
            let class_id = ctx
                .scope_stack
                .iter()
                .rev()
                .find(|(_, kind, _)| matches!(kind, ScopeKind::Class))
                .map(|(id, _, _)| *id);
            if let Some(class_id) = class_id {
                // RHS là call (`Database()`, `np.array()`) → type = callee text;
                // RHS identifier thuần (`self.db = database`) → None (không có
                // type info tin cậy).
                let type_name = node.child_by_field_name("right").and_then(|right| {
                    if right.kind() != "call" {
                        return None;
                    }
                    right
                        .child_by_field_name("function")
                        .and_then(|f| text(&f, ctx.src))
                });
                // Dedup: gán nhiều lần cùng attr trong class → 1 Field.
                let exists = ctx.symbols.iter().any(|s| {
                    s.kind == SymbolKind::Field && s.scope_id == class_id && s.name == fname
                });
                if !exists {
                    let id = ctx.next_id;
                    ctx.next_id += 1;
                    ctx.symbols.push(Symbol {
                        id,
                        name: fname,
                        kind: SymbolKind::Field,
                        scope: ScopeLevel::ObjectField,
                        scope_id: class_id,
                        type_ref: 0,
                        type_name,
                        file: ctx.file.to_string(),
                        line: attr.start_position().row as u32 + 1,
                        end_line: attr.end_position().row as u32 + 1,
                        signature: None,
                        doc: None,
                        annotations: Vec::new(),
                        language: ctx.language.to_string(),
                        impl_trait: None,
                        sig_key: None,
                        module_path: None,
                    });
                }
            }
        }
        // KHÔNG return — RHS vẫn cần đi qua pass chain (calls).
    }

    if let Some(&(_, skind)) = spec.decls.iter().find(|(s, _)| *s == k) {
        // Refine kind theo nội dung node (VD Go: `type_spec` chứa `interface_type`
        // → Interface thay vì Class).
        let skind = spec
            .hooks
            .refine_kind_fn
            .and_then(|f| f(node))
            .unwrap_or(skind);
        if let Some(id) = push_symbol(ctx, node, spec, skind, k) {
            let is_class = spec.class_kinds.contains(&k);
            let is_module = spec.module_kinds.contains(&k);
            let is_scope = is_class || is_module || spec.func_kinds.contains(&k);
            let scope_kind = if is_class {
                ScopeKind::Class
            } else if is_module {
                ScopeKind::Module
            } else {
                // is_scope guarantees func_kinds here.
                ScopeKind::Function
            };
            if is_scope {
                // Lấy tên symbol vừa tạo từ symbols (push_symbol đã insert).
                let scope_name = ctx
                    .symbols
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.name.clone())
                    .unwrap_or_default();
                ctx.scope_stack.push((id, scope_kind, scope_name));
            }
            for ch in named_children(node) {
                collect_symbols(&ch, ctx, spec);
            }
            if is_scope {
                ctx.scope_stack.pop();
            }
            return;
        }
    }
    for ch in named_children(node) {
        collect_symbols(&ch, ctx, spec);
    }
}

fn push_symbol(
    ctx: &mut SymbolCtx,
    node: &Node,
    spec: &'static LangSpec,
    kind: SymbolKind,
    node_kind: &str,
) -> Option<u64> {
    // Declarator gán hàm anonymous (`const a = () => {}`, `var h = func(){}`):
    // bỏ symbol Variable — hàm bên trong sẽ được đặt tên qua anonymous_name_fn,
    // tránh 2 symbol trùng tên (Variable + Function).
    if matches!(kind, SymbolKind::Variable | SymbolKind::Constant) && decl_value_is_func(node, spec)
    {
        return None;
    }
    // C/C++: macro attribute trước qualified ctor (`_CUSTOM_ATTRIBUTE
    // CustomWidget<T>::CustomWidget(...)`) làm tree-sitter đánh ERROR — field
    // `declarator` chỉ vào init_declarator sai; tên ctor nằm trong function_declarator
    // của ERROR child.
    let from_error_ctor = node_kind == "declaration" && error_ctor_name(node).is_some();
    let name_node = if from_error_ctor {
        error_ctor_name(node)
    } else {
        node.child_by_field_name("name")
            .or_else(|| name_from_declarator(node))
            // Pattern identifier (Rust `db: Database`, `let cache = ..`) —
            // TRƯỚC name_type_fallback để không lấy nhầm tên từ field `type`.
            .or_else(|| node.child_by_field_name("pattern"))
            .or_else(|| {
                if spec.name_type_fallback {
                    node.child_by_field_name("type")
                } else {
                    None
                }
            })
            .or_else(|| {
                // Anonymous function/class (JS `export default function() {}`,
                // C anonymous struct) — first_identifier trong body là nhiễu, bỏ qua.
                // Hàm anonymous gán qua biến/property thì mượn tên theo ngữ cảnh
                // (JS `var a = function(){}`, Py `f = lambda: ...`).
                if spec.func_kinds.contains(&node_kind) || spec.class_kinds.contains(&node_kind) {
                    spec.hooks.anonymous_name_fn.and_then(|f| f(node))
                } else {
                    first_identifier(node)
                }
            })
    }?;
    let name = text(&name_node, ctx.src)?;
    if name.is_empty() {
        return None;
    }
    let id = ctx.next_id;
    ctx.next_id += 1;

    let (scope, scope_id) = if spec.param_kinds.contains(&node_kind) {
        (
            ScopeLevel::Parameter,
            ctx.scope_stack.last().map(|(i, _, _)| *i).unwrap_or(0),
        )
    } else if let Some(&(sid, ref kind, _)) = ctx.scope_stack.last() {
        match kind {
            ScopeKind::Class => (ScopeLevel::ObjectField, sid),
            ScopeKind::Module => (ScopeLevel::Global, sid),
            ScopeKind::Function => (ScopeLevel::Local, sid),
        }
    } else {
        (ScopeLevel::Global, 0)
    };

    // `module_path` = đường dẫn module/không gian tên, ví dụ
    // `codegraph_lint::rhai::tests`. Bắt đầu từ `file_module_path(file)` (mỗi
    // tệp là một module), thêm tên các module trong stack — bỏ đoạn trùng ở
    // ranh giới (VD file `rhai.rs` + `mod tests` → `codegraph_lint::rhai::tests`,
    // không thành `codegraph_lint::rhai::rhai::tests`).
    let mut module_path = file_module_path(ctx.file);
    for (_id, kind, module_name) in ctx.scope_stack.iter().rev() {
        if !matches!(kind, ScopeKind::Module) {
            continue;
        }
        let last_segment = module_path.rsplit("::").next().unwrap_or("");
        if last_segment != module_name.as_str() {
            module_path = format!("{}::{}", module_path, module_name);
        }
    }

    // C/C++: `Foo();` / `~Foo();` (khai báo constructor/destructor không body)
    // parse thành `declaration`/`field_declaration` với function_declarator —
    // reclassify Function/Method thay vì Variable/Field (giống khai báo hàm thường).
    let kind = if (node_kind == "declaration" || node_kind == "field_declaration")
        && (from_error_ctor
            || node.child_by_field_name("declarator").map(|d| d.kind())
                == Some("function_declarator"))
    {
        if scope == ScopeLevel::ObjectField {
            SymbolKind::Method
        } else {
            SymbolKind::Function
        }
    } else {
        kind
    };

    // Function nằm trong class/impl (Rust `fn` trong impl, Python def trong class,
    // Go method...) — reclassify thành Method.
    let kind = if kind == SymbolKind::Function && scope == ScopeLevel::ObjectField {
        SymbolKind::Method
    } else {
        kind
    };

    let type_name = match kind {
        SymbolKind::Variable | SymbolKind::Constant | SymbolKind::Field | SymbolKind::Parameter => {
            node.child_by_field_name("type")
                .and_then(|t| text(&t, ctx.src))
        }
        SymbolKind::Class | SymbolKind::Interface | SymbolKind::Enum | SymbolKind::Module => {
            spec.hooks.class_type_name.and_then(|f| f(node, ctx.src))
        }
        _ => None,
    };
    let impl_trait = if matches!(kind, SymbolKind::Class | SymbolKind::Interface) {
        spec.hooks.impl_trait_fn.and_then(|f| f(node, ctx.src))
    } else {
        None
    };
    // Method nhận receiver base type (Go method-set matching).
    let type_name = if kind == SymbolKind::Method && type_name.is_none() {
        spec.hooks
            .receiver_fn
            .and_then(|f| f(node, ctx.src))
            .or(type_name)
    } else {
        type_name
    };
    let sig_key = if matches!(kind, SymbolKind::Method | SymbolKind::Function) {
        spec.hooks.sig_key_fn.and_then(|f| f(node, ctx.src))
    } else {
        None
    };

    let line = name_node.start_position().row as u32 + 1;
    let end_line = node
        .child_by_field_name(spec.markers.body_field)
        .map(|b| b.end_position().row as u32 + 1)
        .unwrap_or_else(|| node.end_position().row as u32 + 1);
    // Typedef/macro: signature = text định nghĩa (hook ƯU TIÊN — declarator
    // chứa phần fn-ptr mà field `type` bỏ sót; extract_signature fallback).
    let signature = (if kind == SymbolKind::Constant {
        spec.hooks.typedef_sig_fn.and_then(|f| f(node, ctx.src))
    } else {
        None
    })
    .or_else(|| extract_signature(node, ctx.src, spec.markers.body_field));
    let annotations = extract_annotations(node, ctx.src, spec.annotation_kinds);

    ctx.symbols.push(Symbol {
        id,
        name,
        kind,
        scope,
        scope_id,
        type_ref: 0,
        type_name,
        file: ctx.file.to_string(),
        line,
        end_line,
        signature,
        doc: None,
        annotations,
        language: ctx.language.to_string(),
        impl_trait,
        sig_key,
        module_path: Some(module_path),
    });
    Some(id)
}

/// Resolve `type_ref` trong cùng file: base name của `type_name` khớp symbol
/// class-like nào thì trỏ tới id của nó.
fn resolve_type_refs(symbols: &mut [Symbol]) {
    let mut by_name: HashMap<String, u64> = HashMap::new();
    for s in symbols.iter() {
        if matches!(
            s.kind,
            SymbolKind::Class | SymbolKind::Interface | SymbolKind::Enum
        ) {
            by_name.entry(s.name.clone()).or_insert(s.id);
        }
    }
    for s in symbols.iter_mut() {
        if s.type_ref != 0 {
            continue;
        }
        let Some(tn) = s.type_name.clone() else {
            continue;
        };
        if let Some(&tid) = by_name.get(&base_type_name(&tn)) {
            s.type_ref = tid;
        }
    }
}

/// Rust: `struct Foo` (def, type_name=None) và `impl Foo` (impl, type_name=`Foo`)
/// là 2 symbol `Class` cùng tên; methods được scoped vào symbol impl. Hàm này
/// gắn methods về symbol def:
/// 1. build `def_by_name`: class-like có `type_name=None` (struct/enum/trait def).
/// 2. mỗi impl (Class có `type_name=Some`) → `type_ref` = def cùng tên.
/// 3. mỗi Method có `scope_id` trỏ vào impl → re-point `scope_id` về def id.
///
/// Kết quả: `scope_index` (xây ở graph) map def id → [fields..., methods...].
fn link_impl_methods_to_def(symbols: &mut [Symbol]) {
    let mut def_by_name: HashMap<String, u64> = HashMap::new();
    for s in symbols.iter() {
        if matches!(
            s.kind,
            SymbolKind::Class | SymbolKind::Interface | SymbolKind::Enum
        ) && s.type_name.is_none()
        {
            def_by_name.entry(s.name.clone()).or_insert(s.id);
        }
    }
    for s in symbols.iter_mut() {
        if s.kind == SymbolKind::Class && s.type_name.is_some() {
            if let Some(&def_id) = def_by_name.get(&s.name) {
                s.type_ref = def_id;
            }
        }
    }
    let type_refs: HashMap<u64, u64> = symbols.iter().map(|s| (s.id, s.type_ref)).collect();
    for s in symbols.iter_mut() {
        if s.kind == SymbolKind::Method {
            if let Some(&parent_ref) = type_refs.get(&s.scope_id) {
                if parent_ref != 0 && parent_ref != s.scope_id {
                    s.scope_id = parent_ref;
                }
            }
        }
    }

    // Đặt type_name cho method nếu chưa có (Rust method trong impl không có
    // receiver type ghi sẵn). Lấy tên từ class def mà method đang thuộc về
    // (scope_id sau khi đã re-point về def id ở trên).
    let id_to_name: HashMap<u64, String> = symbols
        .iter()
        .filter(|s| matches!(s.kind, SymbolKind::Class | SymbolKind::Enum) && s.type_name.is_none())
        .map(|s| (s.id, s.name.clone()))
        .collect();

    for s in symbols.iter_mut() {
        if s.kind == SymbolKind::Method && s.type_name.is_none() {
            if let Some(class_name) = id_to_name.get(&s.scope_id) {
                s.type_name = Some(class_name.clone());
            }
        }
    }
}

/// Rút base name từ type string: `Foo<T>` → `Foo`, `*Foo`/`&Foo` → `Foo`,
/// `pkg.Foo`/`ns::Foo` → `Foo`.
fn base_type_name(tn: &str) -> String {
    let s = match tn.find('<') {
        Some(idx) => &tn[..idx],
        None => tn,
    };
    let s = s.trim().trim_start_matches(['*', '&']);
    s.rsplit(['.', ':']).next().unwrap_or(s).trim().to_string()
}

/// Đồ án module từ path file: `crates/codegraph-lint/src/rhai.rs` →
/// `codegraph_lint::rhai`, `src/utils/mod.rs` → `utils`, file ngoài `src/`
/// → suffix_path (VD `lib.rs` → `lib`, `test_foo.rs` → `test_foo`). Kí tự `-`
/// thay bằng `_`.
fn file_module_path(path: &str) -> String {
    let p = path.trim_start_matches("./");
    let segments: Vec<&str> = p.split('/').collect();
    let mut start = 0;
    if segments.len() > 2 && segments[0] == "crates" {
        start = 1; // bỏ "crates", dùng tên crate làm module gốc
    } else if segments.len() > 1 && segments[0] == "src" {
        start = 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for seg in segments.iter().skip(start) {
        if *seg == "src" || seg.is_empty() {
            continue;
        }
        if *seg == "lib.rs" || *seg == "main.rs" || *seg == "mod.rs" {
            continue;
        }
        let name = seg.trim_end_matches(".rs").replace('-', "_");
        parts.push(name);
    }
    if parts.is_empty() {
        // fallback: dùng tên file (không có extension)
        if let Some(last) = segments.last() {
            parts.push(last.trim_end_matches(".rs").replace('-', "_"));
        } else {
            parts.push(String::new());
        }
    }
    parts.join("::")
}

/// A node that directly or indirectly holds annotation leaves: either a known
/// wrapper container (`modifiers`, `decorators`, `attributes`, `attribute_list`,
/// `attribute_item`) or a leaf annotation kind itself.
fn is_annotation_container(kind: &str, kinds: &'static [&'static str]) -> bool {
    matches!(
        kind,
        "modifiers" | "decorators" | "attributes" | "attribute_list" | "attribute_item"
    ) || kinds.contains(&kind)
}

fn extract_annotations(node: &Node, src: &[u8], kinds: &'static [&'static str]) -> Vec<Annotation> {
    if kinds.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // Attributes attached as children (Java modifiers, C#/PHP attribute_list, ...).
    for ch in named_children(node) {
        collect_annotation(&ch, src, kinds, &mut out);
    }
    // Languages like Rust attach attributes as preceding sibling `attribute_item`
    // nodes rather than as children of the declaration. Collect the contiguous
    // run of attribute containers immediately before this symbol and stop at the
    // first non-container sibling, so we don't grab another item's attributes.
    if let Some(parent) = node.parent() {
        let sibs = named_children(&parent);
        if let Some(pos) = sibs.iter().position(|s| s.id() == node.id()) {
            for sib in sibs[..pos].iter().rev() {
                if is_annotation_container(sib.kind(), kinds) {
                    collect_annotation(sib, src, kinds, &mut out);
                } else {
                    break;
                }
            }
        }
    }
    out
}

fn collect_annotation(
    node: &Node,
    src: &[u8],
    kinds: &'static [&'static str],
    out: &mut Vec<Annotation>,
) {
    if kinds.contains(&node.kind()) {
        let name = node
            .child_by_field_name("name")
            .and_then(|n| text(&n, src))
            .or_else(|| first_identifier_text(node, src))
            .unwrap_or_default();
        let args = annotation_args(node, src);
        let line = node.start_position().row as u32 + 1;
        out.push(Annotation { name, args, line });
    }
    // Wrapper node: Java modifiers, TS decorators, C#/PHP attributes, Rust attribute_item...
    if is_annotation_container(node.kind(), kinds) {
        for ch in named_children(node) {
            collect_annotation(&ch, src, kinds, out);
        }
    }
}

fn annotation_args(node: &Node, src: &[u8]) -> HashMap<String, String> {
    let mut args = HashMap::new();
    for ch in named_children(node) {
        // Java: `annotation_argument_list`; C#/PHP: `attribute_argument_list`.
        if !matches!(
            ch.kind(),
            "annotation_argument_list" | "attribute_argument_list"
        ) {
            continue;
        }
        for (i, arg) in named_children(&ch).into_iter().enumerate() {
            if arg.kind() == "element_value_pair" {
                let key = arg
                    .child_by_field_name("key")
                    .and_then(|k| text(&k, src))
                    .unwrap_or_default();
                let value = arg
                    .child_by_field_name("value")
                    .and_then(|v| text(&v, src))
                    .unwrap_or_default();
                args.insert(key, value);
            } else {
                args.insert(i.to_string(), text(&arg, src).unwrap_or_default());
            }
        }
    }
    args
}

// ==================== Pass 2: chains ====================

fn collect_chains(
    root: &Node,
    src: &[u8],
    spec: &'static LangSpec,
    func_index: &HashMap<(String, u32), u64>,
    class_index: &HashMap<(String, u32), u64>,
    chains: &mut HashMap<u64, Vec<u64>>,
    calls: &mut Vec<CallRecord>,
) {
    if spec.func_kinds.contains(&root.kind()) {
        if let Some(id) = func_id_of(root, src, spec, func_index) {
            let (chain, mut cs) = build_chain(root, src, spec, id);
            chains.insert(id, chain);
            calls.append(&mut cs);
        }
    } else if spec.class_kinds.contains(&root.kind()) {
        // Class không có chain (chỉ có edge function→class từ phía caller).
        // Build chain tối thiểu `[class_id]` để `flow`/`search_flow` không bị
        // "chain not found" — methods của class vẫn có chain riêng của chúng.
        if let Some(id) = class_id_of(root, src, class_index) {
            chains.entry(id).or_insert_with(|| vec![id]);
        }
    }
    for ch in named_children(root) {
        collect_chains(&ch, src, spec, func_index, class_index, chains, calls);
    }
}

fn func_id_of<'a>(
    node: &Node<'a>,
    src: &[u8],
    spec: &'static LangSpec,
    func_index: &HashMap<(String, u32), u64>,
) -> Option<u64> {
    // Phải khớp push_symbol về (name, line): name field → declarator →
    // anonymous_name_fn (hàm gán qua biến) → first_identifier.
    let name_node = node
        .child_by_field_name("name")
        .or_else(|| name_from_declarator(node))
        .or_else(|| spec.hooks.anonymous_name_fn.and_then(|f| f(node)))
        .or_else(|| first_identifier(node))?;
    let name = text(&name_node, src)?;
    let line = name_node.start_position().row as u32 + 1;
    func_index.get(&(name, line)).copied()
}

fn class_id_of(node: &Node, src: &[u8], class_index: &HashMap<(String, u32), u64>) -> Option<u64> {
    let name_node = node
        .child_by_field_name("name")
        .or_else(|| first_identifier(node))?;
    let name = text(&name_node, src)?;
    let line = name_node.start_position().row as u32 + 1;
    class_index.get(&(name, line)).copied()
}

/// Build chain của một function: `[func_id, marker/call, ...]`.
pub fn build_chain(
    node: &Node,
    src: &[u8],
    spec: &'static LangSpec,
    func_id: u64,
) -> (Vec<u64>, Vec<CallRecord>) {
    let mut ctx = ChainCtx {
        src,
        spec,
        func_id,
        chain: vec![func_id],
        calls: Vec::new(),
        flow_try: Vec::new(),
    };
    if let Some(body) = node.child_by_field_name(spec.markers.body_field) {
        walk_chain(&mut ctx, &body, 0, 0, None);
    } else {
        walk_chain(&mut ctx, node, 0, 0, None);
    }
    (ctx.chain, ctx.calls)
}

struct ChainCtx<'a> {
    src: &'a [u8],
    spec: &'static LangSpec,
    func_id: u64,
    chain: Vec<u64>,
    calls: Vec<CallRecord>,
    /// Trạng thái lifecycle của macro try/catch dùng chung mọi ngôn ngữ —
    /// cho phép remap marker theo thứ tự statement (PG style: TRY_START,
    /// body, [TRY_END, CATCH_START, handler, BRANCH_END]...). Stack hỗ trợ
    /// try lồng nhau trong body / handler.
    flow_try: Vec<TryPhase>,
}

/// Phase của một `TRY_START` đang mở trong function đang build.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TryPhase {
    /// Ở trong body try, chưa gặp handler.
    Body,
    /// Ở trong handler (sau `CATCH_START`, chưa đóng bằng `BRANCH_END`).
    Handler,
}

impl Default for ChainCtx<'_> {
    fn default() -> Self {
        unreachable!("ChainCtx is built manually in build_chain")
    }
}
fn walk_chain(
    ctx: &mut ChainCtx,
    node: &Node,
    depth: u32,
    in_loop: u32,
    condition: Option<String>,
) {
    if depth > 200 {
        return;
    }
    let k = node.kind();

    // 0. Concurrency semantics: `go f()` / `defer f()` — marker đặt TRƯỚC call
    // để edge đọc được ngữ cảnh async/deferred (call bên trong emit bình thường).
    if ctx.spec.markers.go_stmt_kinds.contains(&k) {
        chain_push(ctx, codegraph_core::MARKER_GO);
        for ch in named_children(node) {
            walk_chain(ctx, &ch, depth + 1, in_loop, None);
        }
        return;
    }
    if ctx.spec.markers.defer_kinds.contains(&k) {
        chain_push(ctx, codegraph_core::MARKER_DEFER);
        for ch in named_children(node) {
            walk_chain(ctx, &ch, depth + 1, in_loop, None);
        }
        return;
    }
    if ctx.spec.markers.await_kinds.contains(&k) {
        chain_push(ctx, codegraph_core::MARKER_AWAIT);
        for ch in named_children(node) {
            walk_chain(ctx, &ch, depth + 1, in_loop, None);
        }
        return;
    }

    // 1. Call sites.
    if let Some(rule) = ctx.spec.calls.iter().find(|r| r.kind == k) {
        // Flow rule (`[[effect_rules]]`) — macro/magic call → marker:
        // - keep_call=false (PG_TRY/PG_CATCH…): macro không phải call thật —
        //   chỉ emit marker lifecycle, KHÔNG wrap CALL_ENTER/EXIT (wrapper
        //   nuốt marker như callee, phá interpreter catch_stack).
        //   Tham số (vd IF(has_perm(u))) vẫn được walk TRƯỚC marker.
        // - keep_call=true (ereport, longjmp…): emit call như thường, rồi
        //   THROW marker TRẦN sau CALL_EXIT — nếu đặt trong wrapper thì
        //   CALL_ENTER nuốt marker làm callee, THROW không bao giờ processing.
        let flow_hit = macro_flow_hit(ctx, node, rule);
        if let Some(hit) = &flow_hit {
            if !hit.keep_call {
                // Tham số của macro (nếu có) vẫn vào graph trước marker.
                for ch in named_children(node) {
                    walk_chain(ctx, &ch, depth + 1, in_loop, None);
                }
                emit_flow_macro(ctx, hit, node.start_position().row as u32 + 1);
                return;
            }
        }
        chain_push(ctx, MARKER_CALL_ENTER);
        emit_call(ctx, node, rule, in_loop, condition);
        for ch in named_children(node) {
            walk_chain(ctx, &ch, depth + 1, in_loop, None);
        }
        chain_push(ctx, MARKER_CALL_EXIT);
        if let Some(hit) = &flow_hit.filter(|h| h.keep_call) {
            emit_flow_throw(ctx, hit, node.start_position().row as u32 + 1);
        }
        return;
    }

    // 2. If / ternary.
    if ctx.spec.markers.if_kinds.contains(&k) {
        chain_push(ctx, MARKER_IF_TRUE);
        let cond_node = node.child_by_field_name(ctx.spec.markers.if_cond_field);
        let cond_text = cond_node
            .and_then(|c| text(&c, ctx.src))
            .unwrap_or_else(|| condition.clone().unwrap_or_default());
        let if_cond = if cond_text.is_empty() {
            condition.clone()
        } else {
            Some(cond_text)
        };
        // Nhãn trigger của nhánh if (`IF_TRUE: <cond>`); else dùng phủ định.
        if let Some(c) = &if_cond {
            emit_branch_label(ctx, c, node.start_position().row as u32 + 1);
        }
        // Calls TRONG condition (`if (a() && b(c()))`) được emit ngay sau IF_TRUE
        // — trước đây rớt khỏi chain (không tìm/search được).
        if let Some(cn) = cond_node {
            walk_chain(ctx, &cn, depth + 1, in_loop, if_cond.clone());
        }
        let cons = node
            .child_by_field_name(ctx.spec.markers.if_cons_field)
            .or_else(|| first_blockish(node, ctx.spec));
        if let Some(cons) = cons {
            walk_chain(ctx, &cons, depth + 1, in_loop, if_cond.clone());
            let alt = node
                .child_by_field_name(ctx.spec.markers.if_alt_field)
                .or_else(|| alternative_after_else(node, ctx.spec));
            if let Some(alt) = alt {
                if ctx.spec.markers.elif_kinds.contains(&alt.kind()) {
                    walk_alternative(ctx, &alt, depth, in_loop, if_cond);
                } else {
                    chain_push(ctx, MARKER_IF_FALSE);
                    if let Some(c) = &if_cond {
                        emit_branch_label(
                            ctx,
                            &format!("!{c}"),
                            node.start_position().row as u32 + 1,
                        );
                    }
                    walk_alternative(ctx, &alt, depth, in_loop, negate_cond(if_cond));
                }
            }
        } else {
            // Không có consequence field — walk toàn node (degrade, vẫn bắt calls).
            walk_block(ctx, node, depth + 1, in_loop, condition);
        }
        chain_push(ctx, MARKER_BRANCH_END);
        return;
    }

    // 3. Loops.
    if ctx.spec.markers.loop_kinds.contains(&k) {
        chain_push(ctx, MARKER_LOOP);
        // Condition của loop (while/for/do): emit calls trong condition + giữ
        // text làm metadata — trước đây loop mất cả calls lẫn text.
        let cond_node = loop_condition_node(node, ctx.spec);
        // Text điều kiện của chính loop (`while (x)`, `for (i=0; i<n; i++)`).
        // `for x in xs` / `for-each` không có condition → None (không gán nhãn,
        // tránh lẫn với điều kiện `if` bao ngoài).
        let loop_cond_text = cond_node
            .and_then(|c| text(&c, ctx.src))
            .filter(|t| !t.is_empty());
        // KHÔNG fallback về condition của `if` bao ngoài: `for i in range(n)` lồng trong
        // `if c:` sẽ gán nhãn điều kiện CỦA IF cho mọi call trong loop → flood + sai.
        // Loop không có condition riêng thì body calls mang condition = None.
        let loop_cond = loop_cond_text.clone();
        // Nhãn trigger của loop ngay tại marker LOOP.
        if let Some(l) = &loop_cond_text {
            emit_branch_label(ctx, l, node.start_position().row as u32 + 1);
        }
        // do-while/repeat: condition chạy SAU body → emit sau.
        let is_do_while =
            k.contains("do") || k == "repeat_statement" || k == "repeat_while_statement";
        if !is_do_while {
            if let Some(cn) = cond_node {
                walk_chain(ctx, &cn, depth + 1, in_loop + 1, loop_cond.clone());
            }
        }
        if let Some(body) = node.child_by_field_name(ctx.spec.markers.body_field) {
            walk_chain(ctx, &body, depth + 1, in_loop + 1, loop_cond.clone());
        } else {
            walk_block(ctx, node, depth + 1, in_loop + 1, loop_cond.clone());
        }
        if is_do_while {
            if let Some(cn) = cond_node {
                walk_chain(ctx, &cn, depth + 1, in_loop + 1, loop_cond.clone());
            }
        }
        chain_push(ctx, MARKER_LOOP_BACK);
        return;
    }

    // 4. Switch.
    if ctx.spec.markers.switch_kinds.contains(&k) {
        // SWITCH_START: emit before discriminant, will hold discriminant text as label.
        chain_push(ctx, MARKER_SWITCH_START);
        // Discriminant: find the expression after "match" keyword, before match_block.
        // match_expression structure: "match" <discriminant> "{" match_arm+ "}"
        let discriminant_node = node
            .children(&mut node.walk())
            .find(|c| c.is_named() && c.kind() != "match_block");
        if let Some(cn) = discriminant_node {
            walk_chain(ctx, &cn, depth + 1, in_loop, condition.clone());
        }
        // Emit discriminant text as branch label on SWITCH_START.
        if let Some(cn) = discriminant_node {
            if let Some(dt) = text(&cn, ctx.src) {
                if !dt.is_empty() {
                    emit_branch_label(ctx, &dt, node.start_position().row as u32 + 1);
                }
            }
        }
        for case in switch_cases(node, ctx.spec) {
            chain_push(ctx, MARKER_SWITCH_CASE);
            // Nhãn trigger của case (`Cmd::Init`, `1`, `_`, `'store'`).
            if let Some(l) = case_pattern_text(&case, ctx.src) {
                emit_branch_label(ctx, &l, case.start_position().row as u32 + 1);
            }
            // String-literal case label → call-name ảo (search_by_call).
            emit_case_label(ctx, &case, in_loop, condition.clone());
            walk_block(ctx, &case, depth + 1, in_loop, condition.clone());
            chain_push(ctx, MARKER_SWITCH_END);
        }
        chain_push(ctx, MARKER_SWITCH_CLOSE);
        return;
    }

    // 5. Return.
    if ctx.spec.markers.return_kinds.contains(&k) {
        chain_push(ctx, MARKER_RETURN);
        for ch in named_children(node) {
            walk_chain(ctx, &ch, depth + 1, in_loop, condition.clone());
        }
        return;
    }

    // Swift: return/break/continue/throw gộp trong `control_transfer_statement`
    // (keyword là child đầu tiên) — emit marker tương ứng rồi walk phần còn lại.
    if k == "control_transfer_statement" {
        if let Some(kw) = node.child(0).and_then(|c| text(&c, ctx.src)) {
            match kw.as_str() {
                "return" => chain_push(ctx, MARKER_RETURN),
                "break" => chain_push(ctx, MARKER_BREAK),
                "continue" => chain_push(ctx, MARKER_CONTINUE),
                "throw" => chain_push(ctx, MARKER_THROW),
                _ => {}
            }
        }
        for ch in named_children(node) {
            walk_chain(ctx, &ch, depth + 1, in_loop, condition.clone());
        }
        return;
    }

    // 6. Break / continue / throw.
    if ctx.spec.markers.break_kinds.contains(&k) {
        chain_push(ctx, MARKER_BREAK);
        return;
    }
    if ctx.spec.markers.continue_kinds.contains(&k) {
        chain_push(ctx, MARKER_CONTINUE);
        return;
    }
    if ctx.spec.markers.throw_kinds.contains(&k) {
        chain_push(ctx, MARKER_THROW);
        // Nhãn exception type ngay tại THROW (`throw ValueError(...)` →
        // `throw ValueError`) — interpreter dùng để match catch handler.
        let line = node.start_position().row as u32 + 1;
        if let Some(t) = exception_type_of(node, ctx.src) {
            emit_branch_label(ctx, &format!("throw {t}"), line);
        } else {
            emit_branch_label(ctx, "throw", line);
        }
        for ch in named_children(node) {
            walk_chain(ctx, &ch, depth + 1, in_loop, condition.clone());
        }
        return;
    }

    // 7. Try — layout: [TRY_START, ...try body..., TRY_END, CATCH_START, <handler1>,
    //    CATCH_START, <handler2>, ..., FINALLY_START, <finally>, FINALLY_END].
    //    Interpreter giữ runtime catch_stack (push tại TRY_START, pop tại TRY_END)
    //    và khi bắt THROW nhảy tới CATCH_START khớp type (nhãn
    //    `except <Type>`/`catch <Type>` gắn tại CATCH_START; handler không type
    //    khớp mọi exception). FINALLY_START/END đánh dấu vùng cleanup để engine
    //    biết extend của finally body.
    if ctx.spec.markers.try_kinds.contains(&k) {
        chain_push(ctx, MARKER_TRY_START);
        if let Some(body) = node.child_by_field_name(ctx.spec.markers.body_field) {
            walk_chain(ctx, &body, depth + 1, in_loop, condition.clone());
        } else {
            walk_block(ctx, node, depth + 1, in_loop, condition.clone());
        }
        chain_push(ctx, MARKER_TRY_END);
        for ch in named_children(node) {
            if ctx.spec.markers.except_kinds.contains(&ch.kind()) {
                chain_push(ctx, MARKER_CATCH_START);
                // Nhãn handler: `except ValueError:` / `catch (IOException e)` → type.
                let label = except_label(&ch, ctx.src)
                    .map(|l| format!("catch {l}"))
                    .unwrap_or_else(|| "catch".to_string());
                emit_branch_label(ctx, &label, ch.start_position().row as u32 + 1);
                walk_clause(ctx, &ch, depth + 1, in_loop, condition.clone());
                chain_push(ctx, MARKER_BRANCH_END);
            }
        }
        for ch in named_children(node) {
            if ctx.spec.markers.try_else_kinds.contains(&ch.kind()) {
                walk_clause(ctx, &ch, depth + 1, in_loop, condition.clone());
            }
        }
        for ch in named_children(node) {
            if ctx.spec.markers.finally_kinds.contains(&ch.kind()) {
                chain_push(ctx, MARKER_FINALLY_START);
                walk_clause(ctx, &ch, depth + 1, in_loop, condition.clone());
                chain_push(ctx, MARKER_FINALLY_END);
            }
        }
        return;
    }

    // Tag `into_var` vào call record ĐẦU TIÊN được emit sau `since` — đó là call
    /// NGOÀI CÙNG của expression (walk_chain emit pre-order), tức call có kết quả
    /// chính là giá trị của cả chain. Bỏ qua record nhãn nhánh (`call_name` rỗng)
    /// do `emit_branch_label` tạo ra.
    fn tag_into_var(ctx: &mut ChainCtx, since: usize, var: Option<String>, is_new: bool) {
        let Some(v) = var.filter(|v| !v.is_empty()) else {
            return;
        };
        let Some(rec) = ctx.calls[since..]
            .iter_mut()
            .find(|r| !r.call_name.is_empty())
        else {
            return;
        };
        rec.into_var = Some(v);
        rec.is_new_var = is_new;
    }

    // 9. Let declaration (biến mới: `let x = expr`).
    if k == "let_declaration" {
        // Extract variable name from pattern.
        let var = node
            .child_by_field_name("pattern")
            .and_then(|p| first_identifier(&p))
            .and_then(|n| text(&n, ctx.src));
        // Walk the initializer (rhs) to emit calls.
        let calls_before = ctx.calls.len();
        if let Some(value) = node.child_by_field_name("value") {
            walk_chain(ctx, &value, depth + 1, in_loop, condition.clone());
            tag_into_var(ctx, calls_before, var, true);
        }
        return;
    }

    // 10. Assignment expression (cập nhật biến: `x = expr`).
    if k == "assignment_expression" {
        let target = node.child_by_field_name("left");
        let value = node.child_by_field_name("right");
        let var = target.and_then(|t| text(&t, ctx.src));
        if let Some(v) = value {
            let calls_before = ctx.calls.len();
            walk_chain(ctx, &v, depth + 1, in_loop, condition.clone());
            tag_into_var(ctx, calls_before, var, false);
        }
        return;
    }

    // 8. Default: recurse.
    for ch in named_children(node) {
        walk_chain(ctx, &ch, depth, in_loop, condition.clone());
    }
}

/// Walk nhánh else/elif. elif có marker riêng (IF_TRUE + body + BRANCH_END).
fn walk_alternative(
    ctx: &mut ChainCtx,
    alt: &Node,
    depth: u32,
    in_loop: u32,
    condition: Option<String>,
) {
    if ctx.spec.markers.elif_kinds.contains(&alt.kind()) {
        chain_push(ctx, MARKER_IF_TRUE);
        let cond_node = alt.child_by_field_name(ctx.spec.markers.if_cond_field);
        let cond_text = cond_node
            .and_then(|c| text(&c, ctx.src))
            .unwrap_or_else(|| condition.clone().unwrap_or_default());
        let elif_cond = if cond_text.is_empty() {
            condition.clone()
        } else {
            Some(cond_text)
        };
        if let Some(c) = &elif_cond {
            emit_branch_label(ctx, c, alt.start_position().row as u32 + 1);
        }
        if let Some(cn) = cond_node {
            walk_chain(ctx, &cn, depth + 1, in_loop, elif_cond.clone());
        }
        if let Some(cons) = alt.child_by_field_name(ctx.spec.markers.if_cons_field) {
            walk_chain(ctx, &cons, depth + 1, in_loop, elif_cond.clone());
        }
        if let Some(next) = alt.child_by_field_name(ctx.spec.markers.if_alt_field) {
            walk_alternative(ctx, &next, depth, in_loop, negate_cond(elif_cond));
        }
        chain_push(ctx, MARKER_BRANCH_END);
    } else {
        walk_block(ctx, alt, depth, in_loop, condition);
    }
}

fn walk_block(
    ctx: &mut ChainCtx,
    node: &Node,
    depth: u32,
    in_loop: u32,
    condition: Option<String>,
) {
    // Only emit STMT_END between statements in actual block-like nodes.
    // Match arms, if branches, etc. have their own structural markers.
    let is_stmt_block = matches!(
        node.kind(),
        "block"
            | "block_expression"
            | "statement_block"
            | "function_body"
            | "program"
            | "module"
            | "source_file"
    );
    let children: Vec<_> = named_children(node).into_iter().collect();
    for (i, ch) in children.iter().enumerate() {
        walk_chain(ctx, ch, depth, in_loop, condition.clone());
        if is_stmt_block && i + 1 < children.len() {
            chain_push(ctx, MARKER_STMT_END);
        }
    }
}

/// Walk một clause (except/else/finally) — body field nếu có, không thì toàn node.
fn walk_clause(
    ctx: &mut ChainCtx,
    node: &Node,
    depth: u32,
    in_loop: u32,
    condition: Option<String>,
) {
    if let Some(b) = node.child_by_field_name(ctx.spec.markers.body_field) {
        walk_chain(ctx, &b, depth, in_loop, condition);
    } else {
        walk_block(ctx, node, depth, in_loop, condition);
    }
}

fn chain_push(ctx: &mut ChainCtx, marker: u64) {
    ctx.chain.push(marker);
}

fn negate_cond(cond: Option<String>) -> Option<String> {
    cond.map(|c| format!("!{c}"))
}

/// Tìm node condition của loop (while/for/do).
///
/// Đa số ngôn ngữ đặt `condition` field trực tiếp trên loop node (C/Java/JS
/// `while`/`for`). Go bọc init/cond/post trong `for_clause` — field `condition`
/// nằm trên child — và dạng `for cond {}` (while-equivalent) không có field,
/// expression trần là child. Bỏ qua child có field (`for x in xs` — Python/JS
/// `left`/`right` fielded, không phải condition).
fn loop_condition_node<'a>(node: &Node<'a>, spec: &'static LangSpec) -> Option<Node<'a>> {
    if let Some(cn) = node.child_by_field_name(spec.markers.if_cond_field) {
        return Some(cn);
    }
    let body = node.child_by_field_name(spec.markers.body_field);
    for i in 0..node.child_count() {
        let Some(ch) = node.child(i) else { continue };
        if !ch.is_named() || Some(ch) == body || node.field_name_for_child(i as u32).is_some() {
            continue;
        }
        // Go `for_clause` bọc init/cond/post — field nằm trên child.
        if let Some(cn) = ch.child_by_field_name(spec.markers.if_cond_field) {
            return Some(cn);
        }
        // Go dạng `for cond {}`: child expression trần.
        if matches!(
            ch.kind(),
            "binary_expression"
                | "call_expression"
                | "parenthesized_expression"
                | "unary_expression"
        ) {
            return Some(ch);
        }
    }
    None
}

/// Block-like node đầu tiên trong children — consequence fallback khi thiếu
/// field (Swift `if` dùng node `statements` trần).
fn first_blockish<'a>(node: &Node<'a>, spec: &'static LangSpec) -> Option<Node<'a>> {
    named_children(node)
        .into_iter()
        .find(|c| spec.markers.if_block_kinds.contains(&c.kind()))
}

/// Alternative fallback: blockish node đứng sau keyword `else` (Swift có node
/// `else` tên riêng; các ngôn ngữ khác dùng field alternative).
fn alternative_after_else<'a>(node: &Node<'a>, spec: &'static LangSpec) -> Option<Node<'a>> {
    if spec.markers.if_block_kinds.is_empty() {
        return None;
    }
    let children = named_children(node);
    let else_pos = children.iter().position(|c| c.kind() == "else")?;
    children
        .iter()
        .skip(else_pos + 1)
        .find(|c| spec.markers.if_block_kinds.contains(&c.kind()))
        .copied()
}

/// Gom case children của switch node (hỗ trợ wrapper như Java `switch_block`).
fn switch_cases<'a>(node: &Node<'a>, spec: &'static LangSpec) -> Vec<Node<'a>> {
    let is_case = |n: &Node| {
        spec.markers.switch_case_kinds.contains(&n.kind())
            || spec.markers.switch_default_kinds.contains(&n.kind())
    };
    let mut out = Vec::new();
    for ch in named_children(node) {
        if is_case(&ch) {
            out.push(ch);
        } else if spec.markers.switch_block_kinds.contains(&ch.kind()) {
            for cc in named_children(&ch) {
                if is_case(&cc) {
                    out.push(cc);
                }
            }
        }
    }
    out
}

/// Case label **string literal** (`case 'optimize_text':`) — dispatch key theo
/// chuỗi, không phải call thật. Emit placeholder `0` + CallRecord với
/// `call_name = literal` (bỏ quote) để `search_by_call` index được. Không có
/// symbol tương ứng trong repo → không resolve được → giữ unresolved call.
///
/// (Nhãn hiển thị cho UI — kể cả pattern `Cmd::Init`/`1`/`_` — do
/// [`emit_branch_label`] gắn ở vị trí marker, không đi qua đường này.)
fn emit_case_label(ctx: &mut ChainCtx, case: &Node, in_loop: u32, condition: Option<String>) {
    // Field `value` là expression của case (`case X:` → X). Fallback: named child
    // đầu tiên (một số grammar không đặt field).
    let value = case
        .child_by_field_name("value")
        .or_else(|| named_children(case).into_iter().next());
    let Some(value) = value else { return };
    if !is_string_literal_kind(value.kind()) {
        return;
    }
    let Some(lit) = text(&value, ctx.src) else {
        return;
    };
    let Some(name) = string_literal_value(&lit) else {
        return;
    };
    if name.is_empty() {
        return;
    }
    let position = ctx.chain.len();
    ctx.chain.push(0);
    let (effect, effect_desc) = classify_effect(&name);
    ctx.calls.push(CallRecord {
        caller_id: ctx.func_id,
        call_name: name,
        position,
        arg_exprs: Vec::new(),
        line: value.start_position().row as u32 + 1,
        condition,
        is_loop_body: in_loop > 0,
        effect,
        effect_desc,
        target_class: None,
        target_method: None,
        into_var: None,
        is_new_var: false,
        receiver_text: None,
        resolved_via: codegraph_core::ResolutionKind::default(),
        candidates: Vec::new(),
    });
}

/// Nhãn **trigger** của một case/switch (`Cmd::Init`, `Some(v)`, `1`, `_`,
/// `'store'`) — text thô của pattern. Không dùng cho search (đã có đường
/// string-literal ở [`emit_case_label`]); chỉ để mermaid hiện `SWITCH_CASE: <nhãn>`.
fn case_pattern_text(case: &Node, src: &[u8]) -> Option<String> {
    let value = case
        .child_by_field_name("value")
        .or_else(|| case.child_by_field_name("pattern"))
        .or_else(|| {
            named_children(case)
                .into_iter()
                .find(|c| !is_case_body_kind(c.kind()))
        })?;
    text(&value, src).map(|t| t.trim().to_string())
}

/// Node kind là *thân* của một case (không phải pattern) — dùng để fallback lấy
/// pattern khi grammar không đặt field. Bỏ qua block/statement-list/body.
fn is_case_body_kind(kind: &str) -> bool {
    kind.contains("block")
        || kind.contains("statement")
        || kind == "declaration_list"
        || kind == "compound_statement"
}

/// Nhãn handler của `except`/`catch` — `except ValueError:` → `ValueError`.
/// Tìm node đầu tiên không phải body trong except_clause.
///
/// Multi-catch giữ nguyên toàn bộ union: Java `catch (IOException | SQLException e)`
/// → `IOException|SQLException`, để engine subtype-match được từng type.
fn except_label<'a>(node: &Node<'a>, src: &[u8]) -> Option<String> {
    named_children(node)
        .into_iter()
        .find(|c| !is_case_body_kind(c.kind()))
        .and_then(|c| text(&c, src))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .map(|t| {
            // Java `catch (IOException | SQLException e)` → types, bỏ binding `e`.
            let t = t.trim_start_matches('(').trim();
            let types: Vec<&str> = t.split('|').map(str::trim).collect();
            if types.len() > 1 {
                return types
                    .iter()
                    .map(|part| part.split_whitespace().next().unwrap_or(part))
                    .filter(|p| !p.is_empty())
                    .collect::<Vec<_>>()
                    .join("|");
            }
            t.split_whitespace().next().unwrap_or(t).to_string()
        })
}

/// Exception type của một `throw`/`raise` — `raise ValueError("x")` → `ValueError`,
/// `throw new FooException()` → `FooException`. Lấy text của expression con, cắt
/// bỏ `new`/constructor call/attribute truy cập.
fn exception_type_of(node: &Node, src: &[u8]) -> Option<String> {
    let raw = named_children(node)
        .into_iter()
        .next()
        .and_then(|c| text(&c, src))?;
    let mut t = raw.trim();
    if let Some(rest) = t.strip_prefix("new ") {
        t = rest.trim();
    }
    let t = t
        .split(['(', ' ', ':', ';', '\n'])
        .next()
        .unwrap_or(t)
        .trim();
    let t = t.rsplit(['.', ':']).next().unwrap_or(t); // module.Exception → Exception
    (!t.is_empty()).then(|| t.to_string())
}

// Gắn **nhãn nhánh** vào đúng vị trí marker trong chain (không thêm node):
// thêm một `CallRecord` với `position = <marker vừa push>`, `condition = label`,
// `call_name = ""`. Marker không bao giờ có call thật ở cùng position nên record
// này tách hẳn khỏi call — không tạo edge, không lọt vào call-name index, và
// `flow()` đọc lại thành `branch_labels` cho UI (`IF_TRUE: x > 0`, `LOOP: i < n`,
// `SWITCH_CASE: Cmd::Init`).
// ── Macro → marker lifecycle (`[[flow_rules]]`, docs/architecture.md) ──
// Macro try/catch đứng dạng statement tuần tự nên layout marker khác try
// node thật của ngôn ngữ: TRY_START(PG_TRY) → body → *TRY_END + CATCH_START*
// (PG_CATCH, remap!) → handler → *BRANCH_END* (PG_END_TRY, remap!).
// Interpreter hiện có giả định handler nằm ngay sau `TRY_END`
// (`handler_positions`/`skip_handlers`) — remap này thỏa được giả định đó.

/// Flow hit cho macro tại call node — tính tên call giống `emit_call` rồi
/// classify. Gọi TRƯỚC khi wrap `CALL_ENTER/EXIT` vì wrapper nuốt marker như
/// callee, phá interpreter catch_stack.
fn macro_flow_hit(ctx: &ChainCtx, node: &Node, rule: &CallRule) -> Option<FlowHit> {
    let callee = if rule.callee_field.is_empty() {
        named_children(node).into_iter().next()
    } else {
        node.child_by_field_name(rule.callee_field)
    };
    let name = if let Some(f) = rule.name_fn {
        f(node, ctx.src)
    } else {
        callee.as_ref().and_then(|c| text(c, ctx.src))
    }?;
    if name.is_empty() {
        return None;
    }
    classify_flow(&name)
}

/// Emit marker cho macro **không phải call thật** (PG_TRY/PG_CATCH/…,
/// `keep_call = false`): chỉ đóng gói control-flow lifecycle, không CallRecord.
///
/// State machine dùng stack `Vec<TryPhase>` để hỗ trợ try lồng nhau trong
/// body / handler (PG có rất nhiều trường hợp này). LifecyclePG_CATCH remap:
/// đóng try body (`TRY_END` → interpreter skip handlers trong path bình
/// thường) rồi mới mở handler. `PG_END_TRY` → `BRANCH_END` đóng handler, hoặc
/// `TRY_END` đóng try không handler.
fn emit_flow_macro(ctx: &mut ChainCtx, hit: &FlowHit, line: u32) {
    match hit.marker {
        FlowMarker::TryStart => {
            chain_push(ctx, MARKER_TRY_START);
            ctx.flow_try.push(TryPhase::Body);
        }
        FlowMarker::CatchStart => match ctx.flow_try.last() {
            Some(TryPhase::Body) => {
                // PG_CATCH remap: đóng try body, mở handler.
                ctx.flow_try.pop();
                chain_push(ctx, MARKER_TRY_END);
                chain_push(ctx, MARKER_CATCH_START);
                let label = match &hit.label {
                    Some(l) => format!("catch {l}"),
                    None => "catch".to_string(),
                };
                emit_branch_label(ctx, &label, line);
                ctx.flow_try.push(TryPhase::Handler);
            }
            _ => {
                // `catch_start` ngoài scope try — marker mồ côi, bỏ qua
                // (tránh break `handler_positions` / `skip_handlers`).
                tracing::debug!("flow marker `catch_start` ngoài try đang mở — bỏ qua");
            }
        },
        FlowMarker::TryEnd => match ctx.flow_try.pop() {
            Some(TryPhase::Handler) => {
                // Đóng handler bằng BRANCH_END.
                chain_push(ctx, MARKER_BRANCH_END);
            }
            Some(TryPhase::Body) => {
                // Đóng try không handler.
                chain_push(ctx, MARKER_TRY_END);
            }
            None => {
                tracing::debug!("flow marker `try_end` không có try đang mở — bỏ qua");
            }
        },
        FlowMarker::Throw => {
            // Macro throw thuần (keep_call=false): chỉ marker + label.
            chain_push(ctx, MARKER_THROW);
            emit_branch_label(ctx, &throw_label(hit), line);
        }
        FlowMarker::IfTrue => {
            chain_push(ctx, MARKER_IF_TRUE);
            if let Some(l) = &hit.label {
                emit_branch_label(ctx, l, line);
            }
        }
        FlowMarker::IfFalse => chain_push(ctx, MARKER_IF_FALSE),
        FlowMarker::BranchEnd => chain_push(ctx, MARKER_BRANCH_END),
        FlowMarker::Break => chain_push(ctx, MARKER_BREAK),
        FlowMarker::Continue => chain_push(ctx, MARKER_CONTINUE),
        FlowMarker::Loop => chain_push(ctx, MARKER_LOOP),
        FlowMarker::LoopBack => chain_push(ctx, MARKER_LOOP_BACK),
        FlowMarker::Return => chain_push(ctx, MARKER_RETURN),
    }
}

/// Nhãn của marker `throw`: rule có `label` → `throw <label>`; không → `throw`
/// throw vô danh (handler không label match mọi exception).
fn throw_label(hit: &FlowHit) -> String {
    hit.label
        .as_deref()
        .map(|l| format!("throw {l}"))
        .unwrap_or_else(|| "throw".to_string())
}

/// Emit `MARKER_THROW` + nhãn cho một call có rule flow (`keep_call = true`):
/// throw-er (ereport, longjmp…) là call thật — truncate phần try body còn lại
/// là việc của interpreter; CallRecord vẫn được ghi như call thường.
fn emit_flow_throw(ctx: &mut ChainCtx, hit: &FlowHit, line: u32) {
    chain_push(ctx, MARKER_THROW);
    emit_branch_label(ctx, &throw_label(hit), line);
}

fn emit_branch_label(ctx: &mut ChainCtx, label: &str, line: u32) {
    let name = label.trim();
    if name.is_empty() {
        return;
    }
    let position = ctx.chain.len().saturating_sub(1); // marker vừa push
    ctx.calls.push(CallRecord {
        caller_id: ctx.func_id,
        call_name: String::new(),
        position,
        arg_exprs: Vec::new(),
        line,
        condition: Some(name.to_string()),
        is_loop_body: false,
        effect: codegraph_core::EffectType::None,
        effect_desc: None,
        target_class: None,
        target_method: None,
        into_var: None,
        is_new_var: false,
        receiver_text: None,
        resolved_via: codegraph_core::ResolutionKind::default(),
        candidates: Vec::new(),
    });
}

/// Node kind của một string literal — chấp nhận các tên theo từng grammar
/// (TS `string`, Java `string_literal`, Go `interpreted_string_literal`...).
fn is_string_literal_kind(kind: &str) -> bool {
    kind.contains("string")
        || matches!(
            kind,
            "template_string" | "template_literal" | "char_literal" | "quoted_string"
        )
}

/// Rút giá trị chuỗi từ source literal: `'opt'`/`"opt"`/`` `opt` `` → `opt`.
fn string_literal_value(lit: &str) -> Option<String> {
    let l = lit.trim();
    let b = l.as_bytes();
    if b.len() < 2 {
        return None;
    }
    let (open, close) = (b[0] as char, b[b.len() - 1] as char);
    let matched = matches!((open, close), ('\'', '\'') | ('"', '"') | ('`', '`'));
    matched.then(|| l[1..l.len() - 1].to_string())
}

/// Emit placeholder `0` + CallRecord cho một call site.
fn emit_call(
    ctx: &mut ChainCtx,
    node: &Node,
    rule: &'static CallRule,
    in_loop: u32,
    condition: Option<String>,
) {
    let callee = if rule.callee_field.is_empty() {
        named_children(node).into_iter().next()
    } else {
        node.child_by_field_name(rule.callee_field)
    };
    let Some(callee) = callee else { return };
    let name = if let Some(f) = rule.name_fn {
        f(node, ctx.src)
    } else {
        text(&callee, ctx.src)
    };
    let Some(name) = name else { return };
    if name.is_empty() {
        return;
    }
    let position = ctx.chain.len();
    ctx.chain.push(0);

    let mut arg_exprs = Vec::new();
    if let Some(args) = node.child_by_field_name(rule.arguments_field) {
        for ch in named_children(&args) {
            if let Some(t) = text(&ch, ctx.src) {
                arg_exprs.push(t);
            }
        }
    }
    let (effect, effect_desc) = classify_effect(&name);
    let (target_class, target_method) = rule
        .target_fn
        .map(|f| f(node, ctx.src))
        .unwrap_or((None, None));
    // Receiver text: khi callee là `recv.method(...)` — hint cho resolve phase
    // quyết định dynamic dispatch (trait/interface/function pointer).
    let receiver_text = receiver_of_callee(&callee, ctx.src);
    ctx.calls.push(CallRecord {
        caller_id: ctx.func_id,
        call_name: name,
        position,
        arg_exprs,
        line: node.start_position().row as u32 + 1,
        condition,
        is_loop_body: in_loop > 0,
        effect,
        effect_desc,
        target_class,
        target_method,
        into_var: None,
        is_new_var: false,
        receiver_text,
        resolved_via: codegraph_core::ResolutionKind::default(),
        candidates: Vec::new(),
    });
}

/// Text receiver của callee dạng `recv.method()` — node con trước dấu chấm.
/// `field_expression` (Rust/C/Java/Go/TS...) có field `object`; grammar khác
/// fallback về named child đầu tiên. Trả `None` cho call thuần (`plain_fn()`).
fn receiver_of_callee<'a>(callee: &Node<'a>, src: &'a [u8]) -> Option<String> {
    if callee.kind() != "field_expression" && callee.kind() != "attribute" {
        return None;
    }
    let obj = callee
        .child_by_field_name("object")
        .or_else(|| named_children(callee).into_iter().next())?;
    text(&obj, src).filter(|t| !t.is_empty())
}

// ==================== Helpers ====================

pub fn named_children<'a>(node: &Node<'a>) -> Vec<Node<'a>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

pub fn text<'a>(node: &Node<'a>, src: &'a [u8]) -> Option<String> {
    node.utf8_text(src).ok().map(|s| s.to_string())
}

/// Full text của callee expression — default cho mọi ngôn ngữ.
pub fn callee_full_text<'a>(node: &Node<'a>, src: &'a [u8]) -> Option<String> {
    text(node, src)
}

/// Tên dotted từ callee expression — gom identifier/field_identifier theo thứ tự.
pub fn dotted_call_name<'a>(node: &Node<'a>, src: &'a [u8]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut stack = vec![*node];
    while let Some(n) = stack.pop() {
        if matches!(
            n.kind(),
            "identifier" | "field_identifier" | "property_identifier" | "type_identifier"
        ) {
            if let Some(t) = text(&n, src) {
                parts.push(t);
            }
            continue;
        }
        let children = named_children(&n);
        for ch in children.into_iter().rev() {
            stack.push(ch);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("."))
    }
}

fn name_from_declarator<'a>(n: &Node<'a>) -> Option<Node<'a>> {
    let declarator = n.child_by_field_name("declarator")?;
    declarator_name(&declarator)
}

/// C/C++ macro attribute trước qualified ctor → tree-sitter ERROR node; tên ctor
/// thật nằm trong function_declarator bên trong ERROR. DFS tìm declarator đó.
fn error_ctor_name<'a>(node: &Node<'a>) -> Option<Node<'a>> {
    let mut stack: Vec<Node<'a>> = Vec::new();
    for ch in named_children(node) {
        if ch.kind() == "ERROR" {
            stack.push(ch);
        }
    }
    while let Some(n) = stack.pop() {
        if n.kind() == "function_declarator" {
            return declarator_name(&n);
        }
        for c in named_children(&n) {
            stack.push(c);
        }
    }
    None
}

fn declarator_name<'a>(n: &Node<'a>) -> Option<Node<'a>> {
    match n.kind() {
        "identifier" | "field_identifier" | "destructor_name" | "operator_name" => Some(*n),
        "type_identifier" if is_conversion_declarator(n) => Some(*n),
        "init_declarator" | "declarator" | "variable_declarator" => n
            .child_by_field_name("name") // Java/JS/TS: variable_declarator có field `name`
            .or_else(|| n.child_by_field_name("declarator"))
            .and_then(|d| declarator_name(&d)),
        "function_declarator"
        | "pointer_declarator"
        | "reference_declarator"
        | "array_declarator"
        | "parenthesized_declarator"
        | "abstract_function_declarator"
        | "variadic_declarator" => declarator_child(n).and_then(|d| declarator_name(&d)),
        "qualified_identifier" => n.child_by_field_name("name"),
        _ => None,
    }
}

fn declarator_child<'a>(n: &Node<'a>) -> Option<Node<'a>> {
    if let Some(d) = n.child_by_field_name("declarator") {
        return Some(d);
    }
    named_children(n)
        .into_iter()
        .find(|c| is_declarator_kind(c.kind()))
}

fn is_declarator_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_declarator"
            | "pointer_declarator"
            | "reference_declarator"
            | "array_declarator"
            | "parenthesized_declarator"
            | "abstract_function_declarator"
            | "variadic_declarator"
            | "identifier"
            | "field_identifier"
            | "destructor_name"
            | "operator_name"
            | "qualified_identifier"
            | "operator_cast"
            | "init_declarator"
            | "declarator"
            | "variable_declarator"
    )
}

fn is_conversion_declarator(n: &Node) -> bool {
    n.parent()
        .map(|p| p.kind() == "operator_cast")
        .unwrap_or(false)
}

/// Decl Variable/Constant có giá trị là hàm anonymous? Chỉ đi qua các wrapper
/// trung gian của phép gán (expression_list/assignment_statement/variable_list —
/// Go/Lua bọc value) — không vào object/block để khỏi ăn nhầm hàm lồng sâu.
fn decl_value_is_func(node: &Node, spec: &LangSpec) -> bool {
    if spec.hooks.value_func_kinds.is_empty() {
        return false;
    }
    decl_value_is_func_at(node, spec, 0)
}

fn decl_value_is_func_at(node: &Node, spec: &LangSpec, depth: u32) -> bool {
    if depth > 4 {
        return false;
    }
    named_children(node).into_iter().any(|ch| {
        spec.hooks.value_func_kinds.contains(&ch.kind())
            || (matches!(
                ch.kind(),
                "expression_list" | "assignment_statement" | "variable_list"
            ) && decl_value_is_func_at(&ch, spec, depth + 1))
    })
}

/// DFS tìm identifier đầu tiên trong subtree.
pub fn first_identifier<'a>(n: &Node<'a>) -> Option<Node<'a>> {
    let mut stack = vec![*n];
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            "identifier"
                | "type_identifier"
                | "field_identifier"
                | "property_identifier"
                | "simple_identifier"
                | "constant"
        ) {
            return Some(node);
        }
        let children = named_children(&node);
        for ch in children.into_iter().rev() {
            stack.push(ch);
        }
    }
    None
}

fn first_identifier_text(node: &Node, src: &[u8]) -> Option<String> {
    first_identifier(node).and_then(|n| text(&n, src))
}

fn find_function_declarator<'a>(n: &Node<'a>) -> Option<Node<'a>> {
    if n.kind() == "function_declarator" {
        return Some(*n);
    }
    for ch in named_children(n) {
        if let Some(found) = find_function_declarator(&ch) {
            return Some(found);
        }
    }
    None
}

/// Signature = text từ đầu declaration tới hết function declarator (hoặc đầu body).
fn extract_signature(node: &Node, src: &[u8], body_field: &str) -> Option<String> {
    let end = find_function_declarator(node)
        .map(|fd| fd.end_byte())
        .or_else(|| node.child_by_field_name(body_field).map(|b| b.start_byte()))
        .unwrap_or(node.end_byte());
    let start = node.start_byte();
    if end <= start {
        return None;
    }
    let text = std::str::from_utf8(&src[start..end]).ok()?;
    let sig = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if sig.is_empty() {
        None
    } else {
        Some(sig)
    }
}

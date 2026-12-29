#![forbid(unsafe_code)]

#[derive(Debug, Clone)]
pub struct LeanImportInfo {
    pub raw_path: String,
    pub segments: Vec<String>,
    pub line: usize,
    pub is_public: bool,
    pub is_private: bool,
    pub is_meta: bool,
    pub is_all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrScope {
    Global,
    Local,
    Scoped,
}

#[derive(Debug, Clone)]
pub struct AttrItem {
    pub name: String,
    pub scope: AttrScope,
    pub is_removal: bool,
    pub line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclKind {
    Theorem,
    Lemma,
    Def,
    Abbrev,
    Opaque,
    Axiom,
    Structure,
    Class,
    Inductive,
    Instance,
    Example,
    Macro,
    Syntax,
    Elab,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DeclModifiers {
    pub is_private: bool,
    pub is_protected: bool,
    pub is_public: bool,
    pub is_meta: bool,
    pub is_noncomputable: bool,
    pub is_partial: bool,
    pub is_unsafe: bool,
    pub is_local: bool,
    pub is_scoped: bool,
}

#[derive(Debug, Clone)]
pub struct DeclInfo {
    pub kind: DeclKind,
    pub name: String,
    pub qualified_name: String,
    pub modifiers: DeclModifiers,
    pub attrs: Vec<AttrItem>,
    pub line: usize,
    pub end_line: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub body_ast_nodes: usize,
    pub body_hash: Option<u64>,
    pub fields_or_ctors: Vec<String>,
    pub class_name: Option<String>,
    pub target_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OpenInfo {
    pub is_scoped: bool,
    pub targets: Vec<String>,
    pub has_in: bool,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct SetOptionInfo {
    pub option_name: String,
    pub value: String,
    pub has_in: bool,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct AttrCommandInfo {
    pub items: Vec<AttrItem>,
    pub targets: Vec<String>,
    pub has_in: bool,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct NonTerminalSimpInfo {
    pub line: usize,
    pub snippet: String,
    pub enclosing_decl: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TacticBlockInfo {
    pub start_line: usize,
    pub end_line: usize,
    pub line_span: usize,
    pub token_count: usize,
    pub is_nested: bool,
    pub enclosing_decl: Option<String>,
    pub admit_lines: Vec<usize>,
    pub non_terminal_simps: Vec<NonTerminalSimpInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscapeKind {
    Sorry,
    Admit,
    NativeDecide,
    OfReduceBool,
    TrustCompiler,
}

#[derive(Debug, Clone)]
pub struct EscapeTokenInfo {
    pub kind: EscapeKind,
    pub line: usize,
    pub text: String,
    pub enclosing_decl: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LeanSymbolRef {
    pub name: String,
    pub full_path: String,
    pub line: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedLeanFile {
    pub has_module_header: bool,
    pub defines_main: bool,
    pub imports: Vec<LeanImportInfo>,
    pub decls: Vec<DeclInfo>,
    pub opens: Vec<OpenInfo>,
    pub set_options: Vec<SetOptionInfo>,
    pub attr_commands: Vec<AttrCommandInfo>,
    pub tactic_blocks: Vec<TacticBlockInfo>,
    pub escapes: Vec<EscapeTokenInfo>,
    pub trait_uses: Vec<String>,
    pub symbol_refs: Vec<LeanSymbolRef>,
}

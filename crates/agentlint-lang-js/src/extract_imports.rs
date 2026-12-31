#![forbid(unsafe_code)]

use crate::rules::extract_js_package_name;
use agentlint_core::ir::{FileFacts, ImportFact, ReexportFact, SymbolRefFact};
use oxc_ast::ast::{
    ExportAllDeclaration, ExportFromDeclaration, Expression, ImportDeclaration,
    ImportDeclarationSpecifier, ImportExpression,
};

pub(crate) fn record_import_decl(
    facts: &mut FileFacts,
    it: &ImportDeclaration<'_>,
    line: usize,
    is_test_file: bool,
) {
    let raw_path = it.source.value.as_str().unwrap_or_default().to_string();
    let mut is_wildcard = false;
    let mut imported_symbols = Vec::new();
    if let Some(specs) = &it.specifiers {
        for s in specs {
            match s {
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(_) => {
                    is_wildcard = true;
                }
                ImportDeclarationSpecifier::ImportDefaultSpecifier(_) => {
                    imported_symbols.push("default".to_string());
                }
                ImportDeclarationSpecifier::ImportSpecifier(named) => {
                    let sym = named.imported.name().as_str().to_string();
                    if !sym.is_empty() {
                        imported_symbols.push(sym.clone());
                        facts.symbol_refs.push(SymbolRefFact {
                            name: sym.clone(),
                            full_path: format!("{raw_path}::{sym}"),
                            in_test: is_test_file,
                            line,
                        });
                    }
                }
            }
        }
    }
    if is_wildcard {
        imported_symbols.clear();
    }
    let target_package = extract_js_package_name(&raw_path);
    facts.imports.push(ImportFact {
        raw_path,
        target_package,
        target_segments: Vec::new(),
        imported_symbols,
        is_wildcard,
        is_reexport: false,
        is_private_import: false,
        line,
        in_test: is_test_file,
    });
}

pub(crate) fn record_dynamic_import(
    facts: &mut FileFacts,
    it: &ImportExpression<'_>,
    line: usize,
    is_test_file: bool,
) {
    if let Expression::StringLiteral(lit) = &it.source
        && let Some(spec) = lit.value.as_str()
    {
        facts.imports.push(ImportFact {
            raw_path: spec.to_string(),
            target_package: extract_js_package_name(spec),
            target_segments: Vec::new(),
            imported_symbols: Vec::new(),
            is_wildcard: false,
            is_reexport: false,
            is_private_import: false,
            line,
            in_test: is_test_file,
        });
    }
}

pub(crate) fn record_export_all(
    facts: &mut FileFacts,
    it: &ExportAllDeclaration<'_>,
    line: usize,
) {
    let src = it.source.value.as_str().unwrap_or_default().to_string();
    let target_package = extract_js_package_name(&src);
    let is_wildcard = it.exported.is_none();
    let exported_symbols = it
        .exported
        .as_ref()
        .map(|n| vec![(n.name().as_str().to_string(), "*".to_string())])
        .unwrap_or_default();
    let raw_path = if is_wildcard {
        format!("export * from '{src}'")
    } else {
        src.clone()
    };
    facts.reexports.push(ReexportFact {
        raw_path,
        source_path: src.clone(),
        target_package: target_package.clone(),
        target_segments: Vec::new(),
        exported_symbols,
        is_wildcard,
        line,
    });
    facts.imports.push(ImportFact {
        raw_path: src,
        target_package,
        target_segments: Vec::new(),
        imported_symbols: Vec::new(),
        is_wildcard,
        is_reexport: true,
        is_private_import: false,
        line,
        in_test: false,
    });
}

pub(crate) fn record_export_from(
    facts: &mut FileFacts,
    it: &ExportFromDeclaration<'_>,
    line: usize,
) {
    let src = it.source.value.as_str().unwrap_or_default().to_string();
    let target_package = extract_js_package_name(&src);
    let exported_symbols: Vec<(String, String)> = it
        .specifiers
        .iter()
        .map(|s| {
            (
                s.exported.name().as_str().to_string(),
                s.local.name().as_str().to_string(),
            )
        })
        .filter(|(e, l)| !e.is_empty() && !l.is_empty())
        .collect();
    let imported_symbols: Vec<String> = exported_symbols
        .iter()
        .map(|(_, orig)| orig.clone())
        .collect();
    facts.reexports.push(ReexportFact {
        raw_path: src.clone(),
        source_path: src.clone(),
        target_package: target_package.clone(),
        target_segments: Vec::new(),
        exported_symbols,
        is_wildcard: false,
        line,
    });
    facts.imports.push(ImportFact {
        raw_path: src,
        target_package,
        target_segments: Vec::new(),
        imported_symbols,
        is_wildcard: false,
        is_reexport: true,
        is_private_import: false,
        line,
        in_test: false,
    });
}

#![forbid(unsafe_code)]

use agentlint_core::ir::CallFact;
use proc_macro2::TokenTree;
use quote::ToTokens;
use syn::{Attribute, Block, ReturnType, Type, UseTree, Visibility};

/// Exact `syn::Meta`-based detection of test-ONLY attributes:
/// - `#[test]`, `#[tokio::test]`, `#[rstest]`, `#[quickcheck]`, `#[proptest]`
/// - `#[cfg(test)]`, `#[cfg(all(test, ...))]` (returns `true` ONLY when `test` is REQUIRED!)
/// Explicitly returns `false` for `#[cfg(not(test))]`, `#[cfg(any(test, feature = "x"))]`,
/// and `#[cfg(feature = "latest")]`.
pub fn has_test_attr(attrs: &[Attribute]) -> bool {
    for attr in attrs {
        if let Some(last) = attr.path().segments.last()
            && matches!(
                last.ident.to_string().as_str(),
                "test" | "rstest" | "quickcheck" | "proptest"
            )
        {
            return true;
        }
        if attr.path().is_ident("cfg")
            && let syn::Meta::List(ml) = &attr.meta
            && cfg_tokens_require_test(ml.tokens.clone())
        {
            return true;
        }
    }
    false
}

fn cfg_tokens_require_test(tokens: proc_macro2::TokenStream) -> bool {
    use syn::parse::Parser;
    use syn::punctuated::Punctuated;
    let Ok(metas) = Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated.parse2(tokens) else {
        return false;
    };
    !metas.is_empty() && metas.iter().all(meta_requires_test)
}

fn meta_requires_test(meta: &syn::Meta) -> bool {
    use syn::parse::Parser;
    use syn::punctuated::Punctuated;
    match meta {
        syn::Meta::Path(p) => p.is_ident("test"),
        syn::Meta::List(ml) => {
            if ml.path.is_ident("not") {
                false
            } else if ml.path.is_ident("all") {
                let Ok(sub) = Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated
                    .parse2(ml.tokens.clone())
                else {
                    return false;
                };
                sub.iter().any(meta_requires_test)
            } else if ml.path.is_ident("any") {
                let Ok(sub) = Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated
                    .parse2(ml.tokens.clone())
                else {
                    return false;
                };
                !sub.is_empty() && sub.iter().all(meta_requires_test)
            } else {
                false
            }
        }
        syn::Meta::NameValue(_) => false,
    }
}

pub fn has_allow_dead_code(attrs: &[Attribute]) -> bool {
    use syn::parse::Parser;
    use syn::punctuated::Punctuated;
    for attr in attrs {
        if attr.path().is_ident("allow")
            && let syn::Meta::List(ml) = &attr.meta
            && let Ok(metas) =
                Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated.parse2(ml.tokens.clone())
            && metas.iter().any(|m| match m {
                syn::Meta::Path(p) => p.is_ident("dead_code"),
                syn::Meta::List(_) | syn::Meta::NameValue(_) => false,
            })
        {
            return true;
        }
    }
    false
}

pub fn has_non_exhaustive(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .any(|attr| attr.path().is_ident("non_exhaustive"))
}

pub fn is_pub(vis: &Visibility) -> bool {
    matches!(vis, Visibility::Public(_))
}

pub fn return_type_is_result(output: &ReturnType) -> bool {
    let ReturnType::Type(_, ty) = output else {
        return false;
    };
    type_is_result(ty)
}

pub fn type_is_result(ty: &Type) -> bool {
    if let Type::Path(tp) = ty
        && let Some(seg) = tp.path.segments.last()
    {
        return seg.ident == "Result";
    }
    false
}

pub fn derive_module_segments(rel_path: &str) -> (Vec<String>, bool, bool) {
    let after_src = if let Some((_, tail)) = rel_path.split_once("/src/") {
        tail
    } else if let Some(tail) = rel_path.strip_prefix("src/") {
        tail
    } else {
        rel_path
    };

    let without_ext = after_src.strip_suffix(".rs").unwrap_or(after_src);
    let mut parts: Vec<String> = without_ext
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let mut is_entrypoint = false;
    let mut is_lib_root = false;
    if let Some(last) = parts.last() {
        match last.as_str() {
            "lib" => {
                is_entrypoint = parts.len() == 1;
                is_lib_root = parts.len() == 1;
                parts.pop();
            }
            "main" => {
                // `src/main.rs` or `src/bin/<name>/main.rs` are true binary entrypoints.
                is_entrypoint = parts.len() == 1 || parts.first().map(String::as_str) == Some("bin");
                parts.pop();
            }
            "mod" => {
                // Submodule directory roots (`src/foo/mod.rs`) are module files, NOT binary entrypoints.
                parts.pop();
            }
            _ => {
                // `src/bin/<tool>.rs` is also a binary entrypoint.
                if parts.len() == 2 && parts[0] == "bin" {
                    is_entrypoint = true;
                }
            }
        }
    }

    (parts, is_entrypoint, is_lib_root)
}

pub fn collect_macro_calls(
    tokens: proc_macro2::TokenStream,
    in_test: bool,
    enclosing_fn: Option<&str>,
    calls_out: &mut Vec<CallFact>,
    paths_out: &mut Vec<(Vec<String>, usize)>,
) {
    let items: Vec<TokenTree> = tokens.into_iter().collect();
    let mut i = 0usize;
    while i < items.len() {
        match &items[i] {
            TokenTree::Ident(id) => {
                // Skip macro_rules metavariables (`$crate::...`, `$var`).
                let preceded_by_dollar = i > 0
                    && matches!(&items[i - 1], TokenTree::Punct(p) if p.as_char() == '$');
                if !preceded_by_dollar
                    && matches!(items.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == ':' && p.spacing() == proc_macro2::Spacing::Joint)
                    && matches!(items.get(i + 2), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                    && matches!(items.get(i + 3), Some(TokenTree::Ident(_)))
                {
                    let line = id.span().start().line;
                    let mut segs = vec![id.to_string()];
                    let mut j = i;
                    while matches!(items.get(j + 1), Some(TokenTree::Punct(p)) if p.as_char() == ':' && p.spacing() == proc_macro2::Spacing::Joint)
                        && matches!(items.get(j + 2), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                        && let Some(TokenTree::Ident(next_id)) = items.get(j + 3)
                    {
                        segs.push(next_id.to_string());
                        j += 3;
                    }
                    let full_path = segs.join("::");
                    if let Some(TokenTree::Group(g)) = items.get(j + 1)
                        && g.delimiter() == proc_macro2::Delimiter::Parenthesis
                    {
                        let callee_name = segs.last().cloned().unwrap_or_else(|| full_path.clone());
                        calls_out.push(CallFact {
                            callee_name,
                            full_path,
                            in_test,
                            enclosing_fn: enclosing_fn.map(str::to_string),
                            line,
                        });
                    }
                    paths_out.push((segs, line));
                    i = j + 1;
                    continue;
                }
                if let Some(TokenTree::Group(g)) = items.get(i + 1)
                    && g.delimiter() == proc_macro2::Delimiter::Parenthesis
                {
                    let name = id.to_string();
                    calls_out.push(CallFact {
                        callee_name: name.clone(),
                        full_path: name,
                        in_test,
                        enclosing_fn: enclosing_fn.map(str::to_string),
                        line: id.span().start().line,
                    });
                }
            }
            TokenTree::Group(g) => {
                collect_macro_calls(g.stream(), in_test, enclosing_fn, calls_out, paths_out);
            }
            _ => {}
        }
        i += 1;
    }
}

#[derive(Debug, Clone)]
pub struct FlattenedUse {
    pub segments: Vec<String>,
    pub alias: Option<String>,
    pub is_wildcard: bool,
}

pub fn flatten_use_tree(tree: &UseTree, mut prefix: Vec<String>, out: &mut Vec<FlattenedUse>) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            flatten_use_tree(&p.tree, prefix, out);
        }
        UseTree::Name(n) => {
            prefix.push(n.ident.to_string());
            out.push(FlattenedUse {
                segments: prefix,
                alias: None,
                is_wildcard: false,
            });
        }
        UseTree::Rename(r) => {
            prefix.push(r.ident.to_string());
            out.push(FlattenedUse {
                segments: prefix,
                alias: Some(r.rename.to_string()),
                is_wildcard: false,
            });
        }
        UseTree::Glob(_) => {
            out.push(FlattenedUse {
                segments: prefix,
                alias: None,
                is_wildcard: true,
            });
        }
        UseTree::Group(g) => {
            for item in &g.items {
                flatten_use_tree(item, prefix.clone(), out);
            }
        }
    }
}

pub fn simple_type_name(ty: &Type) -> String {
    match ty {
        Type::Path(tp) => tp
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_else(|| ty.to_token_stream().to_string()),
        _ => ty.to_token_stream().to_string(),
    }
}

pub fn fingerprint_block(block: &Block) -> (usize, u64) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut nodes: usize = 0;
    hash_token_stream(block.to_token_stream(), &mut hash, &mut nodes);
    (nodes, hash)
}

fn fnv_mix(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

fn hash_token_stream(stream: proc_macro2::TokenStream, hash: &mut u64, nodes: &mut usize) {
    for tt in stream {
        *nodes += 1;
        match tt {
            TokenTree::Group(g) => {
                let tag = match g.delimiter() {
                    proc_macro2::Delimiter::Parenthesis => b"(",
                    proc_macro2::Delimiter::Brace => b"{",
                    proc_macro2::Delimiter::Bracket => b"[",
                    proc_macro2::Delimiter::None => b"~",
                };
                fnv_mix(hash, tag);
                hash_token_stream(g.stream(), hash, nodes);
                fnv_mix(hash, b")");
            }
            TokenTree::Ident(id) => {
                let s = id.to_string();
                fnv_mix(hash, b"I:");
                fnv_mix(hash, s.as_bytes());
                fnv_mix(hash, b";");
            }
            TokenTree::Punct(p) => {
                let mut buf = [0u8; 4];
                let enc = p.as_char().encode_utf8(&mut buf);
                fnv_mix(hash, b"P:");
                fnv_mix(hash, enc.as_bytes());
            }
            TokenTree::Literal(l) => {
                let s = l.to_string();
                fnv_mix(hash, b"L:");
                fnv_mix(hash, s.as_bytes());
                fnv_mix(hash, b";");
            }
        }
    }
}

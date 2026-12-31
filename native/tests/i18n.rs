//! Check locale parity and unused keys. NSH generates and checks the TypeScript declarations.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

fn extract_params(text: &str) -> BTreeSet<String> {
    let mut params = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' && bytes[i + 1] == b'{' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b'}' {
                params.insert(text[start..end].to_string());
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    params
}

fn collect_ts_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_ts_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "ts" || e == "tsx") {
            out.push(path);
        }
    }
}

fn extract_quoted_literals(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let q = bytes[i];
        if q == b'"' || q == b'\'' {
            let start = i + 1;
            let mut j = start;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b'\n' || bytes[j] == b'\r' {
                    break;
                }
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == q {
                    closed = true;
                    break;
                }
                j += 1;
            }
            if closed
                && let Ok(s) = std::str::from_utf8(&bytes[start..j]) {
                    let looks_like_key = s.contains('.')
                        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
                    if looks_like_key || q == b'"' {
                        out.push(s.to_string());
                        i = j + 1;
                        continue;
                    }
                }
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

fn extract_template_prefixes(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(idx) = rest.find("t(`") {
        let after = &rest[idx + 3..];
        if let Some(interp) = after.find("${") {
            let prefix = &after[..interp];
            if !prefix.contains('`') && !prefix.contains('\n') {
                out.push(prefix.to_string());
            }
        }
        rest = &rest[idx + 3..];
    }
    out
}

#[test]
fn locales_and_usages_are_consistent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("native crate lives under the repository root");
    let mut messages = nsh_i18n::read_translations(root).expect("valid locale files");
    let en = messages.remove("en").expect("en locale");
    let zh = messages.remove("zh").expect("zh locale");
    assert!(!en.is_empty(), "locales/en.yml must not be empty");

    for (key, value) in &en {
        assert!(!value.trim().is_empty(), "en key {key:?} has empty value");
        let zh_val = zh.get(key).unwrap_or_else(|| panic!("zh missing key {key:?}"));
        assert!(!zh_val.trim().is_empty(), "zh key {key:?} has empty value");
        assert_eq!(
            extract_params(value),
            extract_params(zh_val),
            "placeholder mismatch for key {key:?}"
        );
    }
    for key in zh.keys() {
        assert!(en.contains_key(key), "zh has extra key {key:?} missing from en");
    }

    let mut files = vec![root.join("App.tsx")];
    collect_ts_files(&root.join("src"), &mut files);
    let wrapper = root.join("src/i18n/index.ts");

    let mut used_literals = BTreeSet::new();
    let mut template_prefixes = BTreeSet::new();

    for file in files {
        let name = file.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name.ends_with(".test.ts") || name.ends_with(".test.tsx") {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        if file != wrapper {
            assert!(
                !text.contains("\"nsh/i18n\"") && !text.contains("'nsh/i18n'"),
                "{}: import from src/i18n instead of nsh/i18n",
                file.display()
            );
        }
        for lit in extract_quoted_literals(&text) {
            used_literals.insert(lit);
        }
        for prefix in extract_template_prefixes(&text) {
            assert!(
                en.keys().any(|k| k.starts_with(&prefix)),
                "{}: template prefix {prefix:?} matches no translation key",
                file.display()
            );
            template_prefixes.insert(prefix);
        }
    }

    for key in en.keys() {
        let is_used = used_literals.contains(key) || template_prefixes.iter().any(|p| key.starts_with(p));
        assert!(is_used, "unused translation key {key:?} in locales/");
    }
}

#[test]
fn duplicate_translation_keys_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("locales")).unwrap();
    fs::write(tmp.path().join("locales/en.yml"), "title: first\ntitle: second\n").unwrap();
    assert!(nsh_i18n::read_translations(tmp.path()).is_err());
}

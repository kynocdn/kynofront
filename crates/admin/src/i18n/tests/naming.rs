//! The product-name gate.
//!
//! The central fleet manager is called the **KynoCDN Console** — in
//! the operator's language and in the code. One gate keeps the old
//! name out:
//!
//! 1. **The catalog** — a value that still spells the old name tells
//!    the operator that two products manage the node.
//! 2. **The templates** — a template that spells it does the same,
//!    and it gets there without asking the catalog.
//!
//! Both sides are read from the shipped artefacts — the catalogs and
//! the templates — so the wording the gate polices is the wording
//! the operator actually reads.
//!
//! The identifiers keep their names on purpose: the `?tab=dashboard`
//! query parameter, the `nav.dashboard` catalog key, the
//! `active_tab == "dashboard"` comparison, the element ids and the
//! route paths are internal, and the operator never reads them. The
//! template gate therefore looks for the old name as **prose**, not
//! as a substring of every identifier.

use crate::i18n::Lang;
use crate::i18n::catalog::catalog_for;
use crate::i18n::tests::{crate_root, files_with_extension};

/// The old English product name.
const OLD_NAME: &str = "dashboard";

/// The old Chinese product name.
const OLD_NAME_ZH: &str = "仪表盘";

/// The catalog keys whose value may name a third-party product that
/// really is called a "dashboard".
///
/// The list is keyed, not valued — the shape the sibling gates' own
/// whitelists use: a value has to be registered **once**, and the
/// reason is written down next to it. No shipped value needs the
/// exception; the list is here so that the next one that does has a
/// place to go.
const ALLOWED_OLD_NAME: &[(&str, &str)] = &[];

/// The characters an identifier is built from.
///
/// A name glued to one of them is part of an identifier —
/// `nav.dashboard`, `dashboard-status`, `tab=dashboard`,
/// `/api/settings/dashboard/status` — and not prose.
fn is_identifier_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '=' | ':')
}

/// The template with its Askama expressions blanked out.
///
/// The expressions hold identifiers — `active_tab == "dashboard"`,
/// `lang.t("nav.dashboard")` — and never prose. Blanking them keeps
/// the scan from reading an identifier as a word. The newlines stay,
/// so a finding still carries the line it is on.
fn blank_askama(body: &str) -> String {
    const REGIONS: &[(&str, &str)] = &[("{{", "}}"), ("{%", "%}")];
    let mut out = String::with_capacity(body.len());
    let mut index = 0usize;
    while index < body.len() {
        let rest = &body[index..];
        let skipped = REGIONS.iter().find_map(|(open, close)| {
            let start = rest.strip_prefix(open)?;
            let end = start.find(close)?;
            Some(open.len() + end + close.len())
        });
        match skipped {
            Some(end) => {
                out.push_str(&"\n".repeat(rest[..end].matches('\n').count()));
                index += end;
            }
            None => {
                let c = rest.chars().next().expect("the rest is not empty");
                out.push(c);
                index += c.len_utf8();
            }
        }
    }
    out
}

/// The old name in a text, where it is prose.
///
/// A token that carries one of the identifier separators is part of
/// an identifier and is left alone; a bare token that starts with the
/// old name is prose, and prose is what the gate rejects.
fn prose_hits(text: &str) -> Vec<(usize, String)> {
    let mut hits = Vec::new();
    let mut index = 0usize;
    while index < text.len() {
        let c = text[index..].chars().next().expect("the rest is not empty");
        if !is_identifier_char(c) {
            index += c.len_utf8();
            continue;
        }
        let start = index;
        while index < text.len() {
            let c = text[index..].chars().next().expect("the rest is not empty");
            if !is_identifier_char(c) {
                break;
            }
            index += c.len_utf8();
        }
        let token = &text[start..index];
        // A trailing dot is the end of a sentence, not a separator:
        // "the dashboard." is prose, "nav.dashboard" an identifier.
        let token = token.strip_suffix('.').unwrap_or(token);
        if token.contains(['_', '-', '/', '=']) || token.contains('.') {
            continue;
        }
        if token.to_lowercase().starts_with(OLD_NAME) {
            hits.push((start, token.to_string()));
        }
    }
    hits
}

/// The old Chinese name in a text.
///
/// The Chinese name is never part of an identifier, so every
/// occurrence of it is prose.
fn chinese_hits(text: &str) -> Vec<(usize, String)> {
    let mut hits = Vec::new();
    let mut index = 0usize;
    while let Some(at) = text[index..].find(OLD_NAME_ZH) {
        let start = index + at;
        hits.push((start, OLD_NAME_ZH.to_string()));
        index = start + OLD_NAME_ZH.len();
    }
    hits
}

/// The catalog must not name the central manager by its old name.
///
/// The gate walks **both** catalogs: the English one and the Chinese
/// one, which carry the same key set — a name that survives in one
/// of them is still a name the operator reads.
#[test]
fn no_catalog_value_names_the_old_product() {
    let mut values = 0usize;
    for lang in Lang::ALL {
        for (key, value) in catalog_for(lang) {
            if ALLOWED_OLD_NAME.iter().any(|(allowed, _)| *allowed == key) {
                continue;
            }
            values += 1;
            assert!(
                !value.to_lowercase().contains(OLD_NAME),
                "the {lang:?} value of {key} still names the central manager the old \
                 way: {value:?}"
            );
            assert!(
                !value.contains(OLD_NAME_ZH),
                "the {lang:?} value of {key} still names the central manager the old \
                 way: {value:?}"
            );
        }
    }
    // The gate must not pass because it read nothing.
    assert!(values > 0, "the catalog gate read no value at all");
}

/// The templates must not carry the old product name as prose.
///
/// The gate walks every template under `crates/admin/templates/` and
/// reports the file and the line of every hit, so the next reader
/// does not have to search for it.
#[test]
fn no_template_carries_the_old_product_name() {
    let paths = files_with_extension(&crate_root().join("templates"), &["html"]);
    // The gate must not pass because it read nothing.
    assert!(
        !paths.is_empty(),
        "the template gate found no template to read — the walk is broken"
    );
    let mut found: Vec<String> = Vec::new();
    let mut read = 0usize;
    for path in paths {
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        read += 1;
        let cleaned = blank_askama(&body);
        let file = path
            .strip_prefix(crate_root())
            .unwrap_or(&path)
            .display()
            .to_string();
        let hits = prose_hits(&cleaned)
            .into_iter()
            .chain(chinese_hits(&cleaned));
        for (offset, needle) in hits {
            let line = cleaned[..offset].matches('\n').count() + 1;
            found.push(format!("{file}:{line}: {needle:?}"));
        }
    }
    assert!(read > 0, "the template gate read no template at all");
    assert!(
        found.is_empty(),
        "these templates still carry the old product name — the product name comes \
         from the catalog:\n{}",
        found.join("\n")
    );
}
